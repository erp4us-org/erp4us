use super::{Failure, Line, Saved};
use crate::{
    Scope,
    drafts::Draft,
    material_plan::{canonical_id, required_revision, revision, sku},
    supplier_quotes::{Calculation, Draft as Quote},
};
use mongodb::bson::DateTime;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Command {
    #[serde(with = "canonical_id")]
    pub(crate) command_id: Uuid,
    pub(crate) expected_revision: i32,
    pub(crate) sku: String,
    #[serde(deserialize_with = "required_revision")]
    revision: Option<String>,
    #[serde(with = "canonical_id")]
    pub(crate) quote_draft_id: Uuid,
}

impl Command {
    pub(crate) fn validate(&self) -> Result<(), Failure> {
        if self.expected_revision < 1
            || !sku(&self.sku)
            || self.revision.as_deref().is_some_and(|pin| !revision(pin))
        {
            return Err(Failure::Invalid);
        }
        Ok(())
    }

    fn key(&self) -> (&str, Option<&str>) {
        (&self.sku, self.revision.as_deref())
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct Selection {
    plan_id: Uuid,
    terms_revision: i32,
    sku: String,
    revision: Option<String>,
    quote_draft_id: Uuid,
    calculation: Calculation,
    compatible_with_issuance: bool,
}

fn matches_line(line: &Line, calculation: &Calculation) -> bool {
    line.supplier.id == calculation.supplier_id()
        && line
            .original
            .whole_pieces()
            .is_some_and(|pieces| calculation.matches_stock_pieces(pieces))
}

fn compatible(line: &Line, quote: &Quote) -> bool {
    matches_line(line, quote.calculation())
        && quote
            .calculation()
            .matches_legacy_price(line.unit_price.0.money(), line.line_total.money())
}

impl Saved {
    pub(super) fn quote_schema_version(&self) -> i32 {
        if self
            .terms
            .lines
            .iter()
            .filter_map(|line| Some((&line.line, line.configured_quote.as_ref()?)))
            .any(|(line, quote)| !compatible(line, quote))
        {
            // Pre-selection binaries check schemaVersion at issuance. A
            // review-only revision must also fail closed with those writers.
            2
        } else {
            1
        }
    }

    fn selection(&self, command: &Command) -> Result<Selection, Failure> {
        self.quote_selections()
            .find(|selection| {
                (selection.sku.as_str(), selection.revision.as_deref()) == command.key()
                    && selection.quote_draft_id == command.quote_draft_id
            })
            .ok_or(Failure::Unavailable)
    }

    pub(crate) fn check_quote_evidence(&self, scope: Scope) -> Result<(), Failure> {
        for line in &self.terms.lines {
            if let Some(quote) = &line.configured_quote {
                if !self.has_valid_revision() || !matches_line(&line.line, quote.calculation()) {
                    return Err(Failure::Unavailable);
                }
                quote
                    .calculation()
                    .validate_configured(scope)
                    .map_err(|_| Failure::Unavailable)?;
            }
        }
        Ok(())
    }

    pub(crate) fn quote_selections(&self) -> impl Iterator<Item = Selection> + '_ {
        self.terms.lines.iter().filter_map(|line| {
            let quote = line.configured_quote.as_ref()?;
            let (sku, pin) = line.line.original.key();
            Some(Selection {
                plan_id: self.terms.plan_id,
                terms_revision: self.terms.revision,
                sku: sku.into(),
                revision: pin.map(str::to_owned),
                quote_draft_id: quote.id(),
                calculation: quote.calculation().clone(),
                compatible_with_issuance: compatible(&line.line, quote),
            })
        })
    }

    pub(crate) fn quote_selection_replay(
        &self,
        command: &Command,
        actor_id: Uuid,
        scope: Scope,
    ) -> Result<Selection, Failure> {
        if self.selection_command.as_ref() != Some(command) || self.actor_id != actor_id {
            return Err(Failure::Conflict);
        }
        self.check_quote_evidence(scope)?;
        self.selection(command)
    }

    pub(crate) fn select_quote(
        mut self,
        draft: &Draft,
        scope: Scope,
        actor_id: Uuid,
        command: &Command,
        quote: Quote,
    ) -> Result<(Self, Selection), Failure> {
        if !self.matches_draft(draft) {
            return Err(Failure::Unavailable);
        }
        if self.terms.revision != command.expected_revision || quote.id() != command.quote_draft_id
        {
            return Err(Failure::Conflict);
        }
        let line = self
            .terms
            .lines
            .iter_mut()
            .find(|line| line.line.original.key() == command.key())
            .ok_or(Failure::Conflict)?;
        if !matches_line(&line.line, quote.calculation()) {
            return Err(Failure::Conflict);
        }
        line.configured_quote = Some(quote);
        self.terms.revision = command
            .expected_revision
            .checked_add(1)
            .ok_or(Failure::Conflict)?;
        self.expected_revision = command.expected_revision;
        self.command_id = command.command_id;
        self.selection_command = Some(command.clone());
        self.actor_id = actor_id;
        self.saved_at = DateTime::now();
        self.schema_version = self.quote_schema_version();
        self.check_quote_evidence(scope)?;
        let selection = self.selection(command)?;
        Ok((self, selection))
    }

    pub(crate) fn has_review_only_quote(&self) -> bool {
        self.quote_schema_version() == 2
    }
}
