# Demonstrator: single-service restart boundary

An authenticated platform operator can ask whether the configured demonstrator's
`manufacturing` service can be restarted, inspect the exact lifecycle snapshot,
and explicitly confirm that preview. The [v1 owner contract](../../contracts/openapi/diagnostics-restart-preview-v1.yaml)
defines these two Diagnostics operations. The current build returns
`host_unavailable` whenever issuing a preview would require host evidence.

- Use the dedicated `platform.service.restart` **platform** grant on the
  operator-managed identity binding. Health, runtime, log, company-admin and
  business grants do not confer it. No default policy grants it.
- The candidate scope is one non-nil `ERP4US_RESTART_DEPLOYMENT_ID` configured
  on the Diagnostics owner, and one fixed service ID. The deployment ID is an
  opaque UUID, not a Compose project, path or Engine selector. Without a
  configured deployment the boundary is unavailable. Leave the two POST routes
  off public ingress. No Compose, ingress or observer configuration changes are
  required for the fail-closed slice.
- A preview binds the verified actor, target, lifecycle revision and state.
  The caller confirms by returning its ID, the same target and
  `confirm_restart: true` within 60 seconds. The owner checks the current
  snapshot again; the host boundary must then compare-and-restart under its
  lifecycle lock to close the race with a concurrent host operation.
- A valid confirmation yields one terminal result. An identical retry can read
  the result until five minutes after issuance, without issuing another restart.
  Receipts and plans are capped at 128 entries per process. A process restart
  invalidates every outstanding preview. Do not retry an uncertain operation
  with a fresh preview until the operator reconciles the actual host state.
- Diagnostics emits structured audit events with fixed actions and reasons,
  verified actor ID and allowlisted target context where applicable. It does not
  log preview handles, request bodies, bearer tokens or host output. Progress
  is the terminal outcome of confirmation; `restarted` requires verified
  recovery and `recovery_required` does not imply a rollback or a successful
  restart. No durable host audit or live progress is claimed.

## Platform dependency

[Platform #89 at `897f443`](https://github.com/erp4us-org/erp4us-platform/pull/89)
provides a [local stack-wide `erpctl restart`](https://github.com/erp4us-org/erp4us-platform/blob/897f443acd23954864b9397e2f1ca0b64565c025/crates/erpctl/src/main.rs)
and a [typed, locked selective development update](https://github.com/erp4us-org/erp4us-platform/blob/897f443acd23954864b9397e2f1ca0b64565c025/crates/erpctl/src/compose/alpha/component.rs).
Neither implements authenticated per-service restart. [#146](https://github.com/erp4us-org/erp4us/issues/146)
and [#154](https://github.com/erp4us-org/erp4us/issues/154) still need a reviewed,
authenticated local agent and a fixed single-service operation backed by the
shared `erpctl` lifecycle core. The agent must map the opaque deployment ID to
trusted local configuration, capture the effective deployment and service
incarnation in the revision, and atomically check snapshot and expiry under the
same lock used by CLI operations. Before a live adapter is wired, require
bounded dispatch with durable operation IDs/receipts, audit and reconciliation
after interruption, plus success evidence that the selected service became
ready and unrelated containers and data were preserved. Missing or partial host
evidence must keep the action unavailable. The read-only observer is not a
command channel or a source of restart revisions.

Run `cargo test --locked -p diagnostics` for signed synthetic identity and owner
HTTP tests, stale/changed/expired previews, one-use concurrent confirmation,
sanitized responses and simulated outage/recovery. The stateful host fake is
compiled only for tests. This is candidate owner-contract evidence for #316;
it does not qualify live administration or change the #140 deployment gate.
