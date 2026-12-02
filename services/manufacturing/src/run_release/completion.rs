//! Domain proof for recording measurements. The HTTP adapter checks current
//! grants before the store loads the scoped release and persists actuals with
//! an outbox fact. An accepted decision here is never a physical posting.

use super::{Item, MAX_INPUTS, MAX_PIECES, Release, RunKey};
use erp4us_identity::Scope;
use std::collections::BTreeMap;
use uuid::Uuid;

pub(super) mod fact;
pub(super) mod store;

pub(super) struct Measured {
    pub(super) command: Uuid,
    pub(super) released_run: Uuid,
    pub(super) output: i32,
    pub(super) inputs: Vec<(Item, i32)>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Actuals {
    pub(super) output: i32,
    pub(super) inputs: BTreeMap<Item, i32>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Completion {
    pub(super) run: RunKey,
    actor: Uuid,
    command: Uuid,
    pub(super) released_run: Uuid,
    pub(super) actuals: Actuals,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct AcceptedActuals {
    pub(super) command: Completion,
    pub(super) plan: Uuid,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Reject {
    InvalidCommand,
    HiddenRelease,
    SameActor,
    RunChanged,
    QuantityVariance,
}

impl Completion {
    pub(super) fn new(
        scope: Scope,
        order: Uuid,
        line: Uuid,
        assembly: Item,
        measured: Measured,
    ) -> Result<Self, Reject> {
        let run =
            RunKey::verified(scope, order, line, assembly).map_err(|_| Reject::InvalidCommand)?;
        if measured.command.is_nil()
            || measured.released_run.is_nil()
            || !(0..=MAX_PIECES).contains(&measured.output)
            || !(1..=MAX_INPUTS).contains(&measured.inputs.len())
        {
            return Err(Reject::InvalidCommand);
        }
        let mut inputs = BTreeMap::new();
        for (item, pieces) in measured.inputs {
            if !item.valid()
                || item == run.assembly
                || !(0..=MAX_PIECES).contains(&pieces)
                || inputs.insert(item, pieces).is_some()
            {
                return Err(Reject::InvalidCommand);
            }
        }
        Ok(Self {
            run,
            actor: scope.actor,
            command: measured.command,
            released_run: measured.released_run,
            actuals: Actuals {
                output: measured.output,
                inputs,
            },
        })
    }

    fn validate_release(&self, release: &Release) -> Result<(), Reject> {
        if release.intent.run != self.run {
            return Err(Reject::HiddenRelease);
        }
        if release.intent.actor == self.actor {
            return Err(Reject::SameActor);
        }
        if release.id != self.released_run {
            return Err(Reject::RunChanged);
        }
        Ok(())
    }

    fn accept(self, release: &Release) -> Result<AcceptedActuals, Reject> {
        self.validate_release(release)?;
        if self.actuals.output != release.instruction.output_pieces
            || self.actuals.inputs != release.instruction.inputs
        {
            return Err(Reject::QuantityVariance);
        }
        // Carry the actual measurements, never a replacement copied from plan.
        Ok(AcceptedActuals {
            plan: release.intent.expected_plan,
            command: self,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_release::{Instruction, fixture};

    fn leaf(sku: &str) -> Item {
        Item {
            sku: sku.into(),
            revision: None,
        }
    }

    pub(super) fn release() -> Release {
        let (intent, _) = fixture();
        Release {
            id: Uuid::from_u128(8),
            intent,
            instruction: Instruction {
                output_pieces: 10,
                inputs: BTreeMap::from([
                    (leaf("NM-ENDPLATE"), 20),
                    (leaf("NM-PROFILE"), 20),
                    (leaf("NM-SCREW"), 120),
                ]),
            },
        }
    }

    pub(super) fn measured(release: &Release) -> Measured {
        Measured {
            command: Uuid::from_u128(9),
            released_run: release.id,
            output: 10,
            inputs: vec![
                (leaf("NM-PROFILE"), 20),
                (leaf("NM-SCREW"), 120),
                (leaf("NM-ENDPLATE"), 20),
            ],
        }
    }

    pub(super) fn command(release: &Release, measured: Measured) -> Result<Completion, Reject> {
        let run = &release.intent.run;
        Completion::new(
            Scope {
                tenant: run.tenant,
                organization: run.organization,
                actor: Uuid::from_u128(10),
            },
            run.order,
            run.line,
            run.assembly.clone(),
            measured,
        )
    }

    #[test]
    fn only_the_distinct_scoped_actor_can_record_this_exact_released_run() {
        let release = release();
        let accepted = command(&release, measured(&release))
            .unwrap()
            .accept(&release)
            .unwrap();
        assert_eq!(accepted.plan, release.intent.expected_plan);
        assert_eq!(accepted.command.actuals.output, 10);
        assert_eq!(accepted.command.actuals.inputs[&leaf("NM-SCREW")], 120);

        let mut same = command(&release, measured(&release)).unwrap();
        same.actor = release.intent.actor;
        assert_eq!(same.accept(&release), Err(Reject::SameActor));
        let mut foreign = command(&release, measured(&release)).unwrap();
        foreign.run.organization = Uuid::from_u128(11);
        assert_eq!(foreign.accept(&release), Err(Reject::HiddenRelease));
        let mut stale = measured(&release);
        stale.released_run = Uuid::from_u128(12);
        assert_eq!(
            command(&release, stale).unwrap().accept(&release),
            Err(Reject::RunChanged)
        );
    }

    #[test]
    fn any_variance_denies_the_whole_command_but_reordered_actuals_are_identical() {
        let release = release();
        for bad_output in [0, 9, 11] {
            let mut missing = measured(&release);
            missing.output = bad_output;
            assert_eq!(
                command(&release, missing).unwrap().accept(&release),
                Err(Reject::QuantityVariance)
            );
        }
        let mut missing = measured(&release);
        missing.inputs.pop();
        assert_eq!(
            command(&release, missing).unwrap().accept(&release),
            Err(Reject::QuantityVariance)
        );
        let mut changed = measured(&release);
        changed.inputs[0].1 = 19;
        assert_eq!(
            command(&release, changed).unwrap().accept(&release),
            Err(Reject::QuantityVariance)
        );
        let mut duplicate = measured(&release);
        duplicate.inputs.push((leaf("NM-ENDPLATE"), 19));
        assert_eq!(command(&release, duplicate), Err(Reject::InvalidCommand));
        let mut reordered = measured(&release);
        reordered.inputs.reverse();
        assert_eq!(
            command(&release, measured(&release)).unwrap(),
            command(&release, reordered).unwrap()
        );
    }
}
