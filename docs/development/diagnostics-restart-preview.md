# Demonstrator: single-service restart boundary

An authenticated platform operator can ask whether the configured demonstrator's
`manufacturing` service can be restarted, inspect the exact lifecycle snapshot,
and explicitly confirm that preview. The [v1 owner contract](../../contracts/openapi/diagnostics-restart-preview-v1.yaml)
defines these two Diagnostics operations. Issuing a preview requires evidence
from an explicitly configured, authenticated local Platform adapter.

- Use the dedicated `platform.service.restart` **platform** grant on the
  operator-managed identity binding. Health, runtime, log, company-admin and
  business grants do not confer it. No default policy grants it.
- The candidate scope is one non-nil `ERP4US_RESTART_DEPLOYMENT_ID` configured
  on the Diagnostics owner, and the fixed `manufacturing` service ID. The
  deployment ID is an opaque UUID, not a Compose project, path or Engine
  selector. Leave both POST routes off public ingress.
- A preview binds the verified actor, target, lifecycle revision and state.
  The caller confirms by returning its ID, the same target and
  `confirm_restart: true` within 60 seconds. Diagnostics sends the original
  preview and verified actor. The Platform agent compares the whole snapshot
  and expiry under its lifecycle lock before dispatch.
- A valid confirmation yields one terminal result. An identical retry can read
  the result until five minutes after issuance, without another socket dispatch.
  A disconnect from the HTTP client does not cancel an accepted confirmation.
  Receipts and plans are capped at 128 entries per process. A Diagnostics restart
  invalidates every outstanding preview; Platform owns durable dispatch receipts.
  Do not retry an uncertain operation with a fresh preview. Reconcile the actual
  host state using the original preview ID before considering another operation.
- Diagnostics emits structured audit events with fixed actions and reasons,
  verified actor ID and allowlisted target context where applicable. It does not
  log preview handles, request bodies, bearer tokens or host output. Progress
  is the terminal outcome of confirmation; `restarted` requires verified
  recovery and `recovery_required` does not imply a rollback or a successful
  restart. A missing or invalid reply after sending confirmation is uncertain.
  There is no live progress stream.

## Platform dependency

The [local protocol and registration](https://github.com/erp4us-org/erp4us-platform/blob/06cef4f75f9fcf4389ad851c4278f63dc20885d1/docs/development/diagnostics-restart-agent.md)
at [Platform #93](https://github.com/erp4us-org/erp4us-platform/pull/93) head
`06cef4f75f9fcf4389ad851c4278f63dc20885d1` define the candidate counterpart.
Revalidate the exact merged Platform contract before joint integration.

The client is Linux-only. Enable it only with all three operator-managed settings:

| Diagnostics setting | Value |
|---|---|
| `ERP4US_RESTART_DEPLOYMENT_ID` | Non-nil UUID of the registered demo deployment |
| `ERP4US_RESTART_AGENT_SOCKET` | Absolute local path in the trusted, supervisor-managed socket directory |
| `ERP4US_RESTART_AGENT_UID` | Decimal UID of the Platform socket peer as seen by Diagnostics |

Use the Platform registration instructions to isolate each OS identity and
give Diagnostics access to the private adapter directory. The agent checks
the Diagnostics UID; Diagnostics checks the agent UID before sending any bytes.
Diagnostics requires no access to the Docker socket. There is no default
adapter or granted actor; keep registration and its identity policy aligned.
Missing or invalid settings, an unreachable socket or a UID mismatch keep
the restart boundary unavailable. Disable it by removing the client settings
and restarting Diagnostics; retain Platform's journal for reconciliation.

The client sends one bounded JSON request, half-closes the write side, and
validates one bounded response to EOF. It allows one in-flight socket exchange
and has a 45-second deadline covering connect, write and read. An identical
HTTP replay shares the owner outcome, even when the response was lost to the
original caller. If Platform reports `recovery_required`, follow its host
reconciliation procedure. If the socket outcome is unknown, the same owner
confirmation will still report uncertainty; use the Platform journal and the
original preview ID to reconcile the host. The read-only observer is not a
source of restart revisions.

Run `cargo test --locked -p diagnostics` for signed synthetic identity and owner
HTTP tests, stale/changed/expired previews, one-use concurrent confirmation
and a disposable Unix socket fixture for the pinned wire protocol. The fixture
covers peer denial, absent adapter, invalid replies, expired state, and
interrupted dispatch with receipt replay. This is candidate owner-transport
evidence for #320; joint host operation remains under #146/#140, and UI
handling of denial, expiry and uncertain receipts remains under #154.
