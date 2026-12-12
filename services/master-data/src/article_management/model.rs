//! Article management data: lifecycle, standard-part classification and preference.
//!
//! Every field is optional on disk. An Article without this document is a
//! regular, active Article that is not preferred, so legacy data needs no migration.
use serde::{Deserialize, Serialize};

const MAX_REFERENCES: usize = 5;
const MAX_REASON_CHARS: usize = 500;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Lifecycle {
    Draft,
    #[default]
    Active,
    PhaseOut,
    Obsolete,
    Blocked,
}

/// How a company should treat the Article when creating new business documents.
/// Confirmed documents and history are never rewritten by a lifecycle change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NewDocumentUse {
    Allowed,
    Discouraged,
    Denied,
}

impl Lifecycle {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Active => "active",
            Self::PhaseOut => "phase_out",
            Self::Obsolete => "obsolete",
            Self::Blocked => "blocked",
        }
    }

    pub(crate) const fn can_become(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Draft, Self::Active | Self::Blocked | Self::Obsolete)
                | (
                    Self::Active,
                    Self::PhaseOut | Self::Obsolete | Self::Blocked
                )
                | (
                    Self::PhaseOut,
                    Self::Active | Self::Obsolete | Self::Blocked
                )
                | (
                    Self::Blocked,
                    Self::Active | Self::PhaseOut | Self::Obsolete
                )
        )
    }

    pub(crate) const fn requires_reason(self) -> bool {
        matches!(self, Self::PhaseOut | Self::Obsolete | Self::Blocked)
    }

    /// Only an active Article can be recommended to others.
    pub(crate) const fn can_be_preferred(self) -> bool {
        matches!(self, Self::Active)
    }

    pub(crate) const fn can_be_replacement(self) -> bool {
        matches!(self, Self::Draft | Self::Active | Self::PhaseOut)
    }

    pub(crate) const fn new_document_use(self) -> NewDocumentUse {
        match self {
            Self::Active => NewDocumentUse::Allowed,
            Self::PhaseOut => NewDocumentUse::Discouraged,
            Self::Draft | Self::Obsolete | Self::Blocked => NewDocumentUse::Denied,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StandardKind {
    #[default]
    Regular,
    StandardPart,
    CompanyStandard,
}

impl StandardKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Regular => "regular",
            Self::StandardPart => "standard_part",
            Self::CompanyStandard => "company_standard",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Management {
    pub(crate) lifecycle: Lifecycle,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) lifecycle_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) lifecycle_changed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) lifecycle_changed_by: Option<String>,
    pub(crate) standard_kind: StandardKind,
    pub(crate) standard_references: Vec<String>,
    pub(crate) preferred: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) policy_changed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) policy_changed_by: Option<String>,
    pub(crate) image_count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) primary_image_id: Option<String>,
    pub(crate) images_revision: u32,
    pub(crate) replacement_count: u32,
}

/// The catalog-facing facts of an Article.
#[derive(Serialize)]
pub(crate) struct Summary {
    pub(crate) lifecycle: Lifecycle,
    pub(crate) new_document_use: NewDocumentUse,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) lifecycle_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) lifecycle_changed_at: Option<String>,
    pub(crate) standard_kind: StandardKind,
    pub(crate) standard_references: Vec<String>,
    pub(crate) preferred: bool,
    pub(crate) has_image: bool,
    pub(crate) image_count: u32,
    pub(crate) replacement_count: u32,
}

impl Management {
    pub(crate) fn summary(&self) -> Summary {
        Summary {
            lifecycle: self.lifecycle,
            new_document_use: self.lifecycle.new_document_use(),
            lifecycle_reason: self.lifecycle_reason.clone(),
            lifecycle_changed_at: self.lifecycle_changed_at.clone(),
            standard_kind: self.standard_kind,
            standard_references: self.standard_references.clone(),
            preferred: self.preferred,
            has_image: self.image_count > 0,
            image_count: self.image_count,
            replacement_count: self.replacement_count,
        }
    }

    pub(crate) fn initial(lifecycle: Lifecycle, at: &str, actor: &str) -> Self {
        Self {
            lifecycle,
            lifecycle_changed_at: Some(at.to_owned()),
            lifecycle_changed_by: Some(actor.to_owned()),
            ..Self::default()
        }
    }

    pub(crate) fn snapshot(&self) -> Snapshot {
        Snapshot {
            lifecycle: self.lifecycle,
            standard_kind: self.standard_kind,
            standard_references: self.standard_references.clone(),
            preferred: self.preferred,
        }
    }
}

/// The part of the management data that history records before and after a change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    pub(crate) lifecycle: Lifecycle,
    pub(crate) standard_kind: StandardKind,
    pub(crate) standard_references: Vec<String>,
    pub(crate) preferred: bool,
}

pub(crate) fn validate_reason(reason: &str) -> Result<String, &'static str> {
    let reason = reason.trim();
    if reason.is_empty()
        || reason.chars().count() > MAX_REASON_CHARS
        || reason.chars().any(char::is_control)
    {
        return Err("Reason must have 1–500 characters and no control characters");
    }
    Ok(reason.to_owned())
}

pub(crate) struct LifecycleChange {
    pub(crate) management: Management,
    pub(crate) cleared_preference: bool,
}

pub(crate) fn change_lifecycle(
    current: &Management,
    next: Lifecycle,
    reason: Option<&str>,
    at: &str,
    actor: &str,
) -> Result<LifecycleChange, &'static str> {
    if current.lifecycle == next {
        return Err("Article already has this lifecycle state");
    }
    if !current.lifecycle.can_become(next) {
        return Err("Lifecycle transition is not allowed");
    }
    let reason = match (reason, next.requires_reason()) {
        (Some(reason), _) => Some(validate_reason(reason)?),
        (None, true) => return Err("A reason is required for this lifecycle state"),
        (None, false) => None,
    };
    let mut management = current.clone();
    management.lifecycle = next;
    management.lifecycle_reason = reason;
    management.lifecycle_changed_at = Some(at.to_owned());
    management.lifecycle_changed_by = Some(actor.to_owned());
    let cleared_preference = management.preferred && !next.can_be_preferred();
    if cleared_preference {
        management.preferred = false;
    }
    Ok(LifecycleChange {
        management,
        cleared_preference,
    })
}

/// Normalizes a standard reference such as `din 933` to `DIN 933`.
pub(crate) fn normalize_reference(reference: &str) -> Result<String, &'static str> {
    const INVALID: &str = "Standard reference must look like \"DIN 933\" or \"ISO 4017\"";
    let normalized = reference
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_uppercase();
    let (body, designation) = normalized.split_once(' ').ok_or(INVALID)?;
    if !(2..=10).contains(&body.len())
        || !body.bytes().all(|byte| byte.is_ascii_uppercase())
        || designation.len() > 32
        || !designation.bytes().any(|byte| byte.is_ascii_digit())
        || !designation
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b" .:/_-+".contains(&b))
    {
        return Err(INVALID);
    }
    Ok(normalized)
}

pub(crate) struct PolicyInput<'a> {
    pub(crate) kind: StandardKind,
    pub(crate) references: &'a [String],
    pub(crate) preferred: bool,
}

pub(crate) fn change_policy(
    current: &Management,
    input: &PolicyInput<'_>,
    at: &str,
    actor: &str,
) -> Result<Management, &'static str> {
    let mut references = input
        .references
        .iter()
        .map(|reference| normalize_reference(reference))
        .collect::<Result<Vec<_>, _>>()?;
    references.sort_unstable();
    references.dedup();
    if references.len() > MAX_REFERENCES {
        return Err("At most 5 standard references are allowed");
    }
    match input.kind {
        StandardKind::Regular if !references.is_empty() => {
            return Err("A regular Article cannot carry standard references");
        }
        StandardKind::StandardPart if references.is_empty() => {
            return Err("A standard part needs at least one DIN, ISO or other standard reference");
        }
        _ => {}
    }
    if input.preferred && !current.lifecycle.can_be_preferred() {
        return Err("Only an active Article can be preferred");
    }
    let mut management = current.clone();
    management.standard_kind = input.kind;
    management.standard_references = references;
    management.preferred = input.preferred;
    management.policy_changed_at = Some(at.to_owned());
    management.policy_changed_by = Some(actor.to_owned());
    Ok(management)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: &str = "2026-01-01T00:00:00Z";

    fn change(
        from: Lifecycle,
        to: Lifecycle,
        reason: Option<&str>,
    ) -> Result<LifecycleChange, &'static str> {
        let current = Management {
            lifecycle: from,
            preferred: from == Lifecycle::Active,
            ..Management::default()
        };
        change_lifecycle(&current, to, reason, AT, "actor")
    }

    #[test]
    fn legacy_articles_are_active_regular_and_not_preferred() {
        let legacy = Management::default();
        assert_eq!(legacy.lifecycle, Lifecycle::Active);
        assert_eq!(legacy.standard_kind, StandardKind::Regular);
        assert!(!legacy.preferred);
        assert_eq!(legacy.lifecycle.new_document_use(), NewDocumentUse::Allowed);
    }

    #[test]
    fn lifecycle_follows_the_transition_table() {
        use Lifecycle::*;
        let all = [Draft, Active, PhaseOut, Obsolete, Blocked];
        for from in all {
            for to in all {
                let allowed = matches!(
                    (from, to),
                    (Draft, Active | Blocked | Obsolete)
                        | (Active, PhaseOut | Obsolete | Blocked)
                        | (PhaseOut, Active | Obsolete | Blocked)
                        | (Blocked, Active | PhaseOut | Obsolete)
                );
                assert_eq!(from.can_become(to), allowed, "{from:?} -> {to:?}");
            }
        }
        assert!(change(Obsolete, Active, Some("Mistake")).is_err());
        assert!(change(Active, Draft, None).is_err());
    }

    #[test]
    fn restrictive_states_need_a_reason() {
        assert!(change(Lifecycle::Active, Lifecycle::Obsolete, None).is_err());
        assert!(change(Lifecycle::Active, Lifecycle::Blocked, Some(" \t ")).is_err());
        assert!(change(Lifecycle::PhaseOut, Lifecycle::Active, None).is_ok());
        let changed = change(Lifecycle::Active, Lifecycle::PhaseOut, Some(" Successor ")).unwrap();
        assert_eq!(
            changed.management.lifecycle_reason.as_deref(),
            Some("Successor")
        );
    }

    #[test]
    fn leaving_active_clears_the_preference() {
        let changed = change(Lifecycle::Active, Lifecycle::Blocked, Some("Recall")).unwrap();
        assert!(changed.cleared_preference);
        assert!(!changed.management.preferred);
        assert!(
            !change(Lifecycle::Blocked, Lifecycle::Active, None)
                .unwrap()
                .cleared_preference
        );
    }

    #[test]
    fn references_are_normalized_and_validated() {
        assert_eq!(normalize_reference(" din   933 ").as_deref(), Ok("DIN 933"));
        assert_eq!(
            normalize_reference("iso 4017-A2").as_deref(),
            Ok("ISO 4017-A2")
        );
        for invalid in [
            "",
            "933",
            "DIN",
            "D 933",
            "DIN ABC",
            "DIN 9<3",
            &format!("DIN {}", "9".repeat(33)),
        ] {
            assert!(normalize_reference(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn standard_parts_need_references_and_regular_articles_have_none() {
        let current = Management::default();
        let policy = |kind, references: &[&str], preferred| {
            let references: Vec<String> = references.iter().map(|r| (*r).to_owned()).collect();
            change_policy(
                &current,
                &PolicyInput {
                    kind,
                    references: &references,
                    preferred,
                },
                AT,
                "actor",
            )
        };
        assert!(policy(StandardKind::StandardPart, &[], false).is_err());
        assert!(policy(StandardKind::Regular, &["DIN 933"], false).is_err());
        assert!(policy(StandardKind::StandardPart, &["x"], false).is_err());
        assert!(
            policy(
                StandardKind::StandardPart,
                &["a 1", "a 2", "a 3", "a 4", "a 5", "a 6"],
                false
            )
            .is_err()
        );
        let both = policy(
            StandardKind::StandardPart,
            &["iso 4017", "DIN 933", "din 933"],
            true,
        )
        .unwrap();
        assert!(both.preferred);
        assert_eq!(both.standard_references, ["DIN 933", "ISO 4017"]);
        assert!(policy(StandardKind::CompanyStandard, &[], false).is_ok());
    }

    #[test]
    fn only_active_articles_can_be_preferred() {
        let blocked = Management {
            lifecycle: Lifecycle::Blocked,
            ..Management::default()
        };
        let input = PolicyInput {
            kind: StandardKind::Regular,
            references: &[],
            preferred: true,
        };
        assert!(change_policy(&blocked, &input, AT, "actor").is_err());
    }
}
