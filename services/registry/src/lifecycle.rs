use erp4us_identity::Scope;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{fs::File, io, io::Read};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Approval {
    pub publisher_id: String,
    pub bundle_sha256: String,
    tenant_id: Uuid,
    organization_id: Uuid,
    operator_actor_id: Uuid,
}

impl Approval {
    pub fn load(path: &str) -> io::Result<Self> {
        let invalid = || io::Error::other("Invalid observer approval file");
        let mut bytes = Vec::new();
        File::open(path)?.take(4097).read_to_end(&mut bytes)?;
        if bytes.len() > 4096 {
            return Err(invalid());
        }
        let approval: Self = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        let publisher = &approval.publisher_id;
        if approval.bundle_sha256 != crate::bundle::REVIEWED_SHA256
            || approval.tenant_id.is_nil()
            || approval.organization_id.is_nil()
            || approval.operator_actor_id.is_nil()
            || publisher.is_empty()
            || publisher.len() > 128
            || !publisher
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:/".contains(&byte))
        {
            return Err(invalid());
        }
        Ok(approval)
    }

    pub fn matches_scope(&self, scope: Scope) -> bool {
        scope.tenant == self.tenant_id && scope.organization == self.organization_id
    }

    pub fn matches_operator(&self, scope: Scope) -> bool {
        self.matches_scope(scope) && scope.actor == self.operator_actor_id
    }
}

#[derive(Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Registered,
    Active,
    Inactive,
}

impl Phase {
    fn label(self) -> &'static str {
        match self {
            Self::Registered => "registered",
            Self::Active => "active",
            Self::Inactive => "inactive",
        }
    }
}

#[derive(Clone, Copy)]
pub enum Transition {
    Activate,
    Deactivate,
}

impl Transition {
    fn next(self, phase: Phase) -> Option<Phase> {
        match (self, phase) {
            (Self::Activate, Phase::Registered | Phase::Inactive) => Some(Phase::Active),
            (Self::Deactivate, Phase::Active) => Some(Phase::Inactive),
            _ => None,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Registration {
    pub revision: Uuid,
    pub phase: Phase,
    pub manifest: Value,
}

impl Registration {
    pub fn new(manifest: Value, approval: &Approval, scope: Scope) -> Self {
        let registration = Self {
            revision: Uuid::new_v4(),
            phase: Phase::Registered,
            manifest,
        };
        registration.audit("absent", approval, scope);
        registration
    }

    pub fn transition(
        &mut self,
        transition: Transition,
        expected: Uuid,
        approval: &Approval,
        scope: Scope,
    ) -> Result<(), ()> {
        if self.revision != expected {
            return Err(());
        }
        let previous = self.phase;
        self.phase = transition.next(previous).ok_or(())?;
        self.revision = Uuid::new_v4();
        self.audit(previous.label(), approval, scope);
        Ok(())
    }

    fn audit(&self, previous: &str, approval: &Approval, scope: Scope) {
        tracing::info!(
            event = "observer_discovery_transition",
            actor_id = %scope.actor,
            tenant_id = %scope.tenant,
            organization_id = %scope.organization,
            publisher_id = approval.publisher_id,
            bundle_sha256 = approval.bundle_sha256,
            revision = %self.revision,
            previous,
            phase = self.phase.label(),
            "Observer registration changed"
        );
    }
}
