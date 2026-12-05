//! Deterministic, read-only planning for a single purchase line in whole pieces (EA).
//!
//! The caller interprets input with [`Intent::parse`] or [`Intent::new`], then supplies
//! scoped owner reads to [`preview`]. This module has no owner client or dispatch path.

use axum::http::HeaderMap;
use erp4us_identity::{Auth, Scope};
use serde::Serialize;
use uuid::Uuid;

#[derive(Debug, Eq, PartialEq)]
pub enum ArticleLookup<'a> {
    ExactName(&'a str),
    ExactSku(&'a str),
}

#[derive(Debug, Eq, PartialEq)]
pub struct Intent<'a> {
    article: ArticleLookup<'a>,
    pieces: u32,
}

#[derive(Debug, Eq, PartialEq)]
pub enum InvalidIntent {
    UnsupportedSyntax,
    InvalidArticle,
    InvalidQuantity,
}

impl<'a> Intent<'a> {
    /// Supported forms: `Order <quantity> new <Article name> for the machine`
    /// and `Bestelle` / `Bestell mir bitte <quantity> neue <Article name> für die Maschine`.
    /// The Article name is passed verbatim to Master Data's exact-name lookup.
    pub fn parse(text: &'a str) -> Result<Self, InvalidIntent> {
        if text.len() > 560 || text.chars().any(char::is_control) {
            return Err(InvalidIntent::UnsupportedSyntax);
        }
        let text = text.trim();
        let text = text.strip_suffix('.').unwrap_or(text);
        let (body, adjective, twenty) = if let Some(body) = text
            .strip_prefix("Order ")
            .and_then(|text| text.strip_suffix(" for the machine"))
        {
            (body, "new ", "twenty")
        } else if let Some(body) = text
            .strip_prefix("Bestelle ")
            .or_else(|| text.strip_prefix("Bestell mir bitte "))
            .and_then(|text| text.strip_suffix(" für die Maschine"))
        {
            (body, "neue ", "zwanzig")
        } else {
            return Err(InvalidIntent::UnsupportedSyntax);
        };
        let (count, name) = body
            .split_once(' ')
            .and_then(|(count, rest)| Some((count, rest.strip_prefix(adjective)?)))
            .ok_or(InvalidIntent::UnsupportedSyntax)?;
        let pieces = if count == twenty {
            20
        } else {
            if count.starts_with('0') || !count.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(InvalidIntent::InvalidQuantity);
            }
            count.parse().map_err(|_| InvalidIntent::InvalidQuantity)?
        };
        Self::new(ArticleLookup::ExactName(name), pieces)
    }

    /// Structured input uses the same planning path as text. It carries no grants.
    pub fn new(article: ArticleLookup<'a>, pieces: u32) -> Result<Self, InvalidIntent> {
        let valid = match article {
            ArticleLookup::ExactName(name) => {
                !name.trim().is_empty()
                    && name.chars().count() <= 120
                    && !name.chars().any(char::is_control)
            }
            ArticleLookup::ExactSku(sku) => {
                (1..=32).contains(&sku.len())
                    && sku.bytes().all(|byte| {
                        byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'-'
                    })
            }
        };
        if !valid {
            return Err(InvalidIntent::InvalidArticle);
        }
        if !(1..=1_000_000).contains(&pieces) {
            return Err(InvalidIntent::InvalidQuantity);
        }
        Ok(Self { article, pieces })
    }

    pub fn article(&self) -> &ArticleLookup<'a> {
        &self.article
    }

    pub fn pieces(&self) -> u32 {
        self.pieces
    }
}

#[derive(Debug)]
pub enum Origin {
    /// The buyer explicitly wants an ad hoc purchase, regardless of available plans.
    Manual,
    /// No plan has been selected for the referenced machine.
    Unselected,
    Plan {
        plan_id: Uuid,
        expected_revision: i32,
        /// A fresh ID reserved by the caller for this reviewed command.
        command_id: Uuid,
    },
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct Article<'a> {
    pub id: Uuid,
    pub sku: &'a str,
    pub name: &'a str,
    /// Master Data record revision, distinct from a BOM/shortage revision.
    pub revision: u32,
}

pub struct ArticleRead<'a> {
    pub query: ArticleLookup<'a>,
    pub matches: &'a [Article<'a>],
    pub has_more: bool,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct ProductPin<'a> {
    pub sku: &'a str,
    pub revision: &'a str,
}

#[derive(Debug, Eq, PartialEq)]
pub struct PlanReference<'a> {
    pub plan_id: Uuid,
    pub order_id: Uuid,
    pub line_id: Uuid,
    pub product: ProductPin<'a>,
}

/// A positive Inventory `materials[].uncovered` row or a Procurement proposal
/// line. Both owner contracts use EA; zero-balance Inventory rows are excluded.
#[derive(Debug, Eq, PartialEq)]
pub struct Shortage<'a> {
    pub sku: &'a str,
    pub revision: Option<&'a str>,
    pub pieces: u32,
}

pub enum Issuance {
    NotIssued,
    Issued,
    Unavailable,
}

/// Projection of the latest Procurement terms read, for its exact plan and row.
/// Absence of terms is represented only by a scoped 404, never by a failed read.
pub enum TermsRead<'a> {
    NoSavedTerms,
    Saved {
        plan_id: Uuid,
        proposal_id: Uuid,
        revision: i32,
        row: &'a Shortage<'a>,
        supplier_id: Uuid,
        eur_unit_price: &'a str,
    },
    Unavailable,
}

pub struct PlanRead<'a> {
    pub inventory: PlanReference<'a>,
    pub uncovered_materials: &'a [Shortage<'a>],
    pub proposal: PlanReference<'a>,
    pub proposal_id: Uuid,
    pub proposal_lines: &'a [Shortage<'a>],
    pub terms: TermsRead<'a>,
    pub issuance: Issuance,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct Partner<'a> {
    pub id: Uuid,
    pub code: &'a str,
    pub name: &'a str,
    pub is_supplier: bool,
}

/// Trusted, in-process projection of published owner reads for one actor/scope.
/// Do not populate from user claims. Read failures must not be interpreted as
/// successful emptiness. See the purchase intent proof in `contracts/proposals`.
pub struct Evidence<'a> {
    pub scope: Scope,
    pub articles: ArticleRead<'a>,
    /// Explicitly selected, scoped Manufacturing product revision.
    pub machine: Option<ProductPin<'a>>,
    pub plan: Option<PlanRead<'a>>,
    pub partner: Option<Partner<'a>>,
}

#[derive(Debug, Eq, PartialEq)]
pub enum Blocker<'a> {
    ActorDenied,
    ArticleReadMismatch,
    ArticleMissing,
    ArticleAmbiguous {
        matches: &'a [Article<'a>],
        has_more: bool,
    },
    MachineMissing,
    PlanMissing,
    UnsupportedManualOrigin,
    PlanMismatch,
    /// The terms command cannot add, remove or resize any proposal line.
    ShortageDoesNotRepresentIntent,
    OwnerStateUnavailable,
    RevisionChanged {
        expected: i32,
        latest: i32,
    },
    RevisionExhausted,
    PlanAlreadyIssued,
    InvalidCommandReference,
    PriceUnavailable,
    SupplierUnavailable,
}

#[derive(Debug, Eq, PartialEq)]
pub struct Review<'a> {
    pub tenant_id: Uuid,
    pub organization_id: Uuid,
    pub actor_id: Uuid,
    pub article: &'a Article<'a>,
    pub machine: &'a ProductPin<'a>,
    pub proposal_id: Uuid,
    pub pieces: u32,
    pub unit: &'static str,
    pub supplier: &'a Partner<'a>,
    pub total_eur: String,
    pub command: ProposedSaveTerms<'a>,
}

#[derive(Debug, Eq, PartialEq)]
pub struct ProposedSaveTerms<'a> {
    pub plan_id: Uuid,
    pub body: SaveTermsBody<'a>,
}

impl ProposedSaveTerms<'_> {
    pub fn path(&self) -> String {
        format!("/v1/procurement/proposals/by-plan/{}/terms", self.plan_id)
    }
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct SaveTermsBody<'a> {
    command_id: Uuid,
    expected_revision: i32,
    lines: [TermsLine<'a>; 1],
}

#[derive(Debug, Eq, PartialEq, Serialize)]
struct TermsLine<'a> {
    sku: &'a str,
    revision: Option<&'a str>,
    supplier_id: Uuid,
    unit_price: &'a str,
}

/// Compute a proposal for human review, never a saved draft or an order. Grants
/// are checked through the existing identity boundary; the owner still checks
/// all conditions on any subsequent, separate request.
pub fn preview<'a>(
    auth: &Auth,
    headers: &HeaderMap,
    intent: &Intent<'_>,
    origin: &Origin,
    evidence: &'a Evidence<'a>,
) -> Result<Review<'a>, Blocker<'a>> {
    let identity = authorized_scope(origin, evidence.machine.is_some(), |permission| {
        auth.authorize(headers, permission).ok()
    });
    plan(intent, origin, evidence, identity)
}

fn authorized_scope(
    origin: &Origin,
    has_machine: bool,
    authorize: impl Fn(&str) -> Option<Scope>,
) -> Option<Scope> {
    let scope = authorize("master-data.article.read")?;
    let allows = |permission| authorize(permission).is_some_and(|grant| same_scope(&scope, &grant));
    let can_read_machine = !has_machine || allows("manufacturing.plan.read");
    let can_review_plan = !matches!(origin, Origin::Plan { .. })
        || [
            "inventory.material-plan.read",
            "procurement.proposal.read",
            "procurement.proposal.terms.write",
            "procurement.purchase-order.read",
            "master-data.partner.read",
        ]
        .into_iter()
        .all(allows);
    (can_read_machine && can_review_plan).then_some(scope)
}

fn same_scope(a: &Scope, b: &Scope) -> bool {
    a.tenant == b.tenant && a.organization == b.organization && a.actor == b.actor
}

fn plan<'a>(
    intent: &Intent<'_>,
    origin: &Origin,
    evidence: &'a Evidence<'a>,
    identity: Option<Scope>,
) -> Result<Review<'a>, Blocker<'a>> {
    let scope = identity
        .filter(|scope| !scope.actor.is_nil() && same_scope(scope, &evidence.scope))
        .ok_or(Blocker::ActorDenied)?;
    if matches!(origin, Origin::Manual) {
        return Err(Blocker::UnsupportedManualOrigin);
    }
    let article = resolve_article(intent, &evidence.articles)?;
    let machine = evidence.machine.as_ref().ok_or(Blocker::MachineMissing)?;
    let Origin::Plan {
        plan_id,
        expected_revision,
        command_id,
    } = *origin
    else {
        return Err(Blocker::PlanMissing);
    };
    if plan_id.is_nil() || command_id.is_nil() || expected_revision < 0 {
        return Err(Blocker::InvalidCommandReference);
    }
    let plan = evidence.plan.as_ref().ok_or(Blocker::PlanMissing)?;
    let row = match_shortage(plan, machine, plan_id, article, intent.pieces)?;
    let (supplier_id, eur_unit_price) = reviewed_terms(plan, row, expected_revision)?;
    let unit_cents = unit_cents(eur_unit_price).ok_or(Blocker::PriceUnavailable)?;
    let supplier = evidence
        .partner
        .as_ref()
        .filter(|partner| !supplier_id.is_nil() && partner.id == supplier_id && partner.is_supplier)
        .ok_or(Blocker::SupplierUnavailable)?;
    let total_cents = unit_cents * u64::from(intent.pieces);
    Ok(Review {
        tenant_id: scope.tenant,
        organization_id: scope.organization,
        actor_id: scope.actor,
        article,
        machine,
        proposal_id: plan.proposal_id,
        pieces: intent.pieces,
        unit: "EA",
        supplier,
        total_eur: format!("{}.{:02}", total_cents / 100, total_cents % 100),
        command: ProposedSaveTerms {
            plan_id,
            body: SaveTermsBody {
                command_id,
                expected_revision,
                lines: [TermsLine {
                    sku: row.sku,
                    revision: row.revision,
                    supplier_id,
                    unit_price: eur_unit_price,
                }],
            },
        },
    })
}

fn resolve_article<'a>(
    intent: &Intent<'_>,
    articles: &ArticleRead<'a>,
) -> Result<&'a Article<'a>, Blocker<'a>> {
    if intent.article != articles.query {
        return Err(Blocker::ArticleReadMismatch);
    }
    let article = match (articles.matches, articles.has_more) {
        ([], false) => return Err(Blocker::ArticleMissing),
        ([article], false) => article,
        (matches, has_more) => return Err(Blocker::ArticleAmbiguous { matches, has_more }),
    };
    let matches_query = match intent.article {
        ArticleLookup::ExactName(name) => article.name == name,
        ArticleLookup::ExactSku(sku) => article.sku == sku,
    };
    if !matches_query || article.id.is_nil() || article.revision == 0 {
        return Err(Blocker::ArticleReadMismatch);
    }
    Ok(article)
}

fn match_shortage<'a>(
    plan: &PlanRead<'a>,
    machine: &ProductPin<'_>,
    plan_id: Uuid,
    article: &Article<'_>,
    pieces: u32,
) -> Result<&'a Shortage<'a>, Blocker<'a>> {
    if plan.inventory.plan_id != plan_id
        || plan.inventory.product != *machine
        || plan.inventory != plan.proposal
        || plan.inventory.order_id.is_nil()
        || plan.inventory.line_id.is_nil()
        || plan.proposal_id.is_nil()
    {
        return Err(Blocker::PlanMismatch);
    }
    let [row] = plan.proposal_lines else {
        return Err(Blocker::ShortageDoesNotRepresentIntent);
    };
    if plan.uncovered_materials != plan.proposal_lines
        || row.sku != article.sku
        || row.pieces != pieces
        || Intent::new(ArticleLookup::ExactSku(row.sku), row.pieces).is_err()
        || row.revision.is_some_and(|revision| {
            !(1..=32).contains(&revision.len())
                || !revision
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        })
    {
        return Err(Blocker::ShortageDoesNotRepresentIntent);
    }
    Ok(row)
}

fn reviewed_terms<'a>(
    plan: &PlanRead<'a>,
    shortage: &Shortage<'_>,
    expected_revision: i32,
) -> Result<(Uuid, &'a str), Blocker<'a>> {
    match plan.issuance {
        Issuance::Issued => return Err(Blocker::PlanAlreadyIssued),
        Issuance::Unavailable => return Err(Blocker::OwnerStateUnavailable),
        Issuance::NotIssued => {}
    }
    let latest = match plan.terms {
        TermsRead::NoSavedTerms => 0,
        TermsRead::Saved {
            revision,
            plan_id,
            proposal_id,
            row,
            ..
        } if revision > 0
            && plan_id == plan.proposal.plan_id
            && proposal_id == plan.proposal_id
            && row == shortage =>
        {
            revision
        }
        _ => return Err(Blocker::OwnerStateUnavailable),
    };
    if expected_revision != latest {
        return Err(Blocker::RevisionChanged {
            expected: expected_revision,
            latest,
        });
    }
    if latest == i32::MAX {
        return Err(Blocker::RevisionExhausted);
    }
    let TermsRead::Saved {
        supplier_id,
        eur_unit_price,
        ..
    } = plan.terms
    else {
        return Err(Blocker::PriceUnavailable);
    };
    Ok((supplier_id, eur_unit_price))
}

fn unit_cents(price: &str) -> Option<u64> {
    let (euros, cents) = price.split_once('.')?;
    if !(1..=7).contains(&euros.len())
        || (euros.len() > 1 && euros.starts_with('0'))
        || cents.len() != 2
        || !euros
            .bytes()
            .chain(cents.bytes())
            .all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    Some(euros.parse::<u64>().ok()? * 100 + cents.parse::<u64>().ok()?)
}

#[cfg(test)]
mod tests;
