//! Opt-in manufacturing execution. Callers must authorize before either
//! lookup, independently verify readiness, and enforce both uniqueness keys.

use erp4us_identity::Scope;
use std::collections::BTreeMap;
use uuid::Uuid;

mod completion;
mod http;
mod peer;
#[cfg(feature = "preview-execution-proof")]
pub(super) mod runtime;
mod store;

pub(super) const PREVIEW_SCOPE: (Uuid, Uuid) = (
    uuid::uuid!("ddcae139-c1e8-47d2-8b48-349cb6f30ce5"),
    uuid::uuid!("3e793fb5-75a7-45f6-8f66-45a58fcec674"),
);
#[cfg(feature = "preview-execution-proof")]
pub(super) const AUTOMATION_SCOPE: (Uuid, Uuid) = (
    PREVIEW_SCOPE.0,
    uuid::uuid!("feb9ba8d-4caa-458d-9f07-fa3aa38e2ea1"),
);
const MAX_PIECES: i32 = 1_000_000;
const MAX_INPUTS: usize = 32;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Item {
    sku: String,
    revision: Option<String>,
}

impl Item {
    fn valid(&self) -> bool {
        (1..=64).contains(&self.sku.len())
            && self
                .sku
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-')
            && self.revision.as_ref().is_none_or(|rev| {
                (1..=32).contains(&rev.len())
                    && rev
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RunKey {
    tenant: Uuid,
    organization: Uuid,
    order: Uuid,
    line: Uuid,
    assembly: Item,
}

impl RunKey {
    fn verified(scope: Scope, order: Uuid, line: Uuid, assembly: Item) -> Result<Self, Reject> {
        if [scope.tenant, scope.organization, scope.actor, order, line]
            .iter()
            .any(Uuid::is_nil)
            || !assembly.valid()
            || assembly.revision.is_none()
        {
            return Err(Reject::InvalidCommand);
        }
        Ok(Self {
            tenant: scope.tenant,
            organization: scope.organization,
            order,
            line,
            assembly,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Intent {
    run: RunKey,
    actor: Uuid,
    command: Uuid,
    expected_plan: Uuid,
}

impl Intent {
    fn new(
        scope: Scope,
        order: Uuid,
        line: Uuid,
        assembly: Item,
        command: Uuid,
        expected_plan: Uuid,
    ) -> Result<Self, Reject> {
        if command.is_nil() || expected_plan.is_nil() {
            return Err(Reject::InvalidCommand);
        }
        Ok(Self {
            run: RunKey::verified(scope, order, line, assembly)?,
            actor: scope.actor,
            command,
            expected_plan,
        })
    }
}

struct HeldInput {
    item: Item,
    required: i32,
    held: i32,
    missing: i32,
}

// The peer adapter must validate its scope and declared versions before
// constructing this evidence. The actor's request cannot supply this type.
struct Observation {
    run: RunKey,
    observed_for: Uuid,
    plan: Uuid,
    output_pieces: i32,
    ready: bool,
    inputs: Vec<HeldInput>,
}

#[derive(Debug, PartialEq, Eq)]
struct Instruction {
    output_pieces: i32,
    inputs: BTreeMap<Item, i32>,
}

#[derive(Debug, PartialEq, Eq)]
struct Release {
    id: Uuid,
    intent: Intent,
    instruction: Instruction,
}

#[derive(Debug, PartialEq, Eq)]
enum Reject {
    InvalidCommand,
    InvalidEvidence,
    PlanChanged,
    InputsBlocked,
    AlreadyReleased,
    CommandConflict,
}

#[derive(Debug, PartialEq, Eq)]
enum ReadinessFailure {
    Forbidden,
    NotFound,
    Ineligible,
    Unavailable,
}

/// Return the original release before any owner lookup. Enforce both keys in
/// the atomic insert; an absent result is not a lifetime write claim.
fn recover<'a>(
    intent: &Intent,
    by_run: Option<&'a Release>,
    by_command: Option<&'a Release>,
) -> Result<Option<&'a Release>, Reject> {
    if by_run.is_some_and(|row| row.intent.run != intent.run)
        || by_command.is_some_and(|row| {
            row.intent.command != intent.command
                || row.intent.run.tenant != intent.run.tenant
                || row.intent.run.organization != intent.run.organization
        })
    {
        return Err(Reject::InvalidEvidence);
    }
    match (by_run, by_command) {
        (None, None) => Ok(None),
        (Some(current), None) if current.intent.command != intent.command => {
            Err(Reject::AlreadyReleased)
        }
        (_, Some(prior)) if prior.intent != *intent => Err(Reject::CommandConflict),
        (Some(current), Some(prior)) if current == prior && !prior.id.is_nil() => Ok(Some(prior)),
        _ => Err(Reject::InvalidEvidence),
    }
}

fn instruct(intent: &Intent, evidence: &Observation) -> Result<Instruction, Reject> {
    if evidence.run != intent.run
        || evidence.observed_for != intent.actor
        || evidence.plan.is_nil()
        || !(1..=MAX_PIECES).contains(&evidence.output_pieces)
        || !(1..=MAX_INPUTS).contains(&evidence.inputs.len())
    {
        return Err(Reject::InvalidEvidence);
    }
    if intent.expected_plan != evidence.plan {
        return Err(Reject::PlanChanged);
    }
    let mut blocked = false;
    let mut inputs = BTreeMap::new();
    for input in &evidence.inputs {
        if !input.item.valid()
            || input.item == intent.run.assembly
            || !(1..=MAX_PIECES).contains(&input.required)
            || !(0..=input.required).contains(&input.held)
            || input.missing != input.required - input.held
            || inputs.insert(input.item.clone(), input.required).is_some()
        {
            return Err(Reject::InvalidEvidence);
        }
        blocked |= input.missing > 0;
    }
    if evidence.ready == blocked {
        return Err(Reject::InvalidEvidence);
    }
    if blocked {
        return Err(Reject::InputsBlocked);
    }
    Ok(Instruction {
        output_pieces: evidence.output_pieces,
        inputs,
    })
}

#[cfg(test)]
fn fixture() -> (Intent, Observation) {
    let scope = Scope {
        tenant: Uuid::from_u128(1),
        organization: Uuid::from_u128(2),
        actor: Uuid::from_u128(3),
    };
    let intent = Intent::new(
        scope,
        Uuid::from_u128(4),
        Uuid::from_u128(5),
        Item {
            sku: "NM-1100".into(),
            revision: Some("A".into()),
        },
        Uuid::from_u128(6),
        Uuid::from_u128(7),
    )
    .unwrap();
    let evidence = Observation {
        run: intent.run.clone(),
        observed_for: intent.actor,
        plan: intent.expected_plan,
        output_pieces: 10,
        ready: false,
        inputs: vec![HeldInput {
            item: Item {
                sku: "NM-ENDPLATE".into(),
                revision: None,
            },
            required: 20,
            held: 14,
            missing: 6,
        }],
    };
    (intent, evidence)
}

#[test]
fn release_requires_the_exact_frozen_plan_and_all_committed_inputs() {
    let (intent, mut evidence) = fixture();
    assert_eq!(instruct(&intent, &evidence), Err(Reject::InputsBlocked));
    evidence.ready = true;
    assert_eq!(instruct(&intent, &evidence), Err(Reject::InvalidEvidence));
    evidence.inputs[0].held = 20;
    evidence.inputs[0].missing = 0;
    let instruction = instruct(&intent, &evidence).unwrap();
    assert_eq!(instruction.output_pieces, 10);
    assert_eq!(instruction.inputs[&evidence.inputs[0].item], 20);
    evidence.observed_for = Uuid::from_u128(8);
    assert_eq!(instruct(&intent, &evidence), Err(Reject::InvalidEvidence));
    evidence.observed_for = intent.actor;
    evidence.plan = Uuid::from_u128(8);
    assert_eq!(instruct(&intent, &evidence), Err(Reject::PlanChanged));
    evidence.run.organization = Uuid::from_u128(9);
    assert_eq!(instruct(&intent, &evidence), Err(Reject::InvalidEvidence));
}

#[test]
fn only_the_original_scoped_actor_command_can_replay() {
    let (intent, mut evidence) = fixture();
    assert_eq!(recover(&intent, None, None), Ok(None));
    evidence.ready = true;
    evidence.inputs[0].held = 20;
    evidence.inputs[0].missing = 0;
    let original = Release {
        id: Uuid::from_u128(10),
        intent: intent.clone(),
        instruction: instruct(&intent, &evidence).unwrap(),
    };
    assert_eq!(
        recover(&intent, Some(&original), Some(&original)),
        Ok(Some(&original))
    );
    assert_eq!(
        recover(&intent, Some(&original), None),
        Err(Reject::InvalidEvidence)
    );
    let mut stale = intent.clone();
    stale.expected_plan = Uuid::from_u128(11);
    assert_eq!(
        recover(&stale, Some(&original), Some(&original)),
        Err(Reject::CommandConflict)
    );
    let mut another = intent;
    another.actor = Uuid::from_u128(11);
    assert_eq!(
        recover(&another, Some(&original), Some(&original)),
        Err(Reject::CommandConflict)
    );
    another.command = Uuid::from_u128(12);
    assert_eq!(
        recover(&another, Some(&original), None),
        Err(Reject::AlreadyReleased)
    );
    another.run.tenant = Uuid::from_u128(13);
    assert_eq!(
        recover(&another, Some(&original), None),
        Err(Reject::InvalidEvidence)
    );
}
