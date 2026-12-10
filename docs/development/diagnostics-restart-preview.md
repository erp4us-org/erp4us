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

The [local protocol and registration](https://github.com/erp4us-org/erp4us-platform/blob/4c07e9d44a9a5426033329b92a3ba1653fa13172/docs/development/diagnostics-restart-agent.md)
at the merge of [Platform #93](https://github.com/erp4us-org/erp4us-platform/pull/93)
define the candidate counterpart. The joint fixture below builds that merge
and the Diagnostics HTTP owner at the merge of [#321](https://github.com/erp4us-org/erp4us/pull/321).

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
interrupted dispatch with receipt replay. This is owner-transport evidence
for #320.

## Run the isolated joint host fixture (#327)

The [hosted proof lane](../../.github/workflows/diagnostics-restart-proof.yml)
is opt-in for the same-repository `sortie/issue-327` PR into `main`. After
reviewing the exact head (including the workflow, runner and Compose fixture),
an ERP4us repository owner or organization member can submit a **Comment**
review from **Files changed → Review changes** with this exact review body:
`Run diagnostics restart proof`. This is a review comment, not PR approval.
The job requires the review commit to match the PR head at submission and
fetches that immutable SHA. A push or ordinary PR CI run does not opt in.
Run the review again on the new head after any changes.

The job uses a fresh GitHub-hosted `ubuntu-24.04` VM, the runner's non-root
user and local Docker Engine, and one Compose project per run attempt. It
needs no token permissions, secrets, registry login, persisted checkout
credentials, privileged container or `sudo`. The
[fixture](../../tests/integration/diagnostics_restart.py) fetches Diagnostics
merge `49e501b426ec3da8ec6fb10c2880eee34583045d` and Platform merge
`4c07e9d44a9a5426033329b92a3ba1653fa13172` anonymously from their public
repositories and builds both binaries with their pinned Rust 1.100.0
toolchain and lockfiles. The published alpha source pin `ca5dd674` is
independent of this proof.

For a manual run of the reviewed fixture on a disposable host, use:

- A non-root operator (UID other than `42001`), with access to a dedicated
  local **rootful** Docker Engine with a root-owned socket and Compose v2 or
  newer. The daemon must share the host filesystem, allow read-only bind
  mounts with Unix sockets and preserve host UID/GID mappings (no user
  namespace remapping). Use the
  assigned unused `COMPOSE_PROJECT_NAME` exclusively for this run (lowercase
  alphanumerics and hyphens, beginning with an alphanumeric, max 63 characters).
  No remote Docker context. Keep the host Engine socket with the operator.
- Python 3.11+, Git, OpenSSL, Rustup, a C compiler/linker and CMake.
  Build on Ubuntu 24.04 so the native Diagnostics binary is compatible with
  the pinned Debian Trixie fixture runtime. Allow anonymous access to public
  Git, Rust/Cargo downloads and the digest-pinned Docker Hub fixture images.
  Use an empty Docker client config and no registry logins.
- Set a short absolute `TMPDIR` (e.g. `$RUNNER_TEMP` on the hosted VM) for
  scratch space and caches; the generated host Unix socket must fit Linux's
  107-byte pathname limit. Do not share the build cache with other jobs or
  run concurrently in the same project.

From the reviewed Backend checkout:

```sh
export CARGO_HOME="$TMPDIR/restart-cargo"
export CARGO_TARGET_DIR="$TMPDIR/restart-target"
export DOCKER_CONFIG="$(mktemp -d "$TMPDIR/restart-docker.XXXXXX")"
export ERP4US_RUN_DIAGNOSTICS_RESTART_FIXTURE=1
python3 -B tests/integration/diagnostics_restart.py
```

The fixture runs the real Diagnostics HTTP executable as UID `42001` and the
real `erpctl restart-agent` under the host operator UID. Diagnostics receives
only the public issuer policy/JWKS, executable and private adapter directory
via a read-only mount. Its HTTP listener stays on container loopback. An
internal broker lets Diagnostics bootstrap; no service publishes any ports.
The signing key and Platform journal stay on the host. The Platform-owned
Compose fixture supplies synthetic Manufacturing (a boot counter, data
volume and Docker healthcheck) and an unrelated service. This qualifies the
lifecycle boundary, not the Manufacturing business stack or live OIDC.

A passing run checks:

- A signed, explicitly granted operator versus missing credentials, a wrong
  audience, a health-only operator and a business writer; an otherwise granted
  second actor cannot confirm the first actor's preview. Target allowlisting,
  disabled configuration and both Unix peer UID mismatches fail closed.
- The journal contains the exact signed-in actor and original HTTP preview.
  Returning that preview ID with explicit confirmation causes one restart;
  concurrent HTTP retry shares the outcome and a durable replay after agent
  restart causes no new boot. The same container is healthy with a newer start
  time; the unrelated container ID/start time and synthetic data are unchanged.
- A host incarnation change yields `409/state_changed`. After the real expiry
  interval, HTTP and the Platform socket independently reject the original
  preview with `preview_gone`, without dispatch.
- The host agent is killed after Docker starts the same container but before
  readiness is possible. HTTP receives `503/recovery_required`, the original
  receipt and block survive agent restart, and new previews are refused.
  Unhealthy reconciliation fails. A manual repair under the shared lock and
  `erpctl restart-agent recover` clear the block without redispatch or
  rewriting the uncertain receipt. After Diagnostics is recreated it no
  longer has that preview, while Platform still retains the receipt.

The runner checks that the project is empty before use and tears it down
with `docker compose down --volumes`, then checks for leftover project
containers, networks and volumes. In the PR record the hosted job link,
attempt, reviewed fixture SHA, source pins and result from the run summary.
Report a prerequisite refusal or a failed assertion with the exact job and
keep the PR in draft. The assigned Sortie sandbox has rootless Docker; it
cannot establish the required host identity and socket bind-mount evidence.
Passing repository CI or exact-pin builds alone do not establish joint runtime
proof, product readiness or VPS qualification.

## Operator recovery and UI handoff (#154)

Disable by removing the Diagnostics restart settings and stopping the agent
once in-flight work is reconciled. Preserve the deployment root and journal.
Reconciliation verifies that the **original** container is healthy and clears
the recovery block; it does not undo a restart, restore data or certify
whether an interrupted command completed. If the original container cannot
be reconciled, investigate on the host and retire the registration rather
than clearing the journal or dispatching against a replacement. Fixture
volume deletion is teardown of synthetic data, not a recovery procedure.

For [UI #154](https://github.com/erp4us-org/erp4us/issues/154), present the
original target and snapshot before requiring an explicit confirmation.
Keep controls behind the dedicated grant and honor owner denial. Report
`state_changed` and `preview_gone` as no restart having started for that
attempt; request a fresh preview only when appropriate. For a lost response,
retry the identical confirmation to retrieve its result. For
`recovery_required`, keep the original preview ID for the operator and show
that host reconciliation is needed; do not offer a fresh restart as a retry.
An owner restart can lose the HTTP receipt, so `preview_gone` on a retry
after a lost response does not resolve the earlier uncertainty. Show verified
readiness only for `restarted/restart_verified`. A passing fixture run supplies
owner and adapter evidence for those states; UI, systemd and VPS rollout need
separate qualification.
