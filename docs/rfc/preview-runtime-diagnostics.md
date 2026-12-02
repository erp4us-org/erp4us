# Diagnose the local preview runtime

**Status: [approved for the disposable, synthetic loopback preview](https://github.com/erp4us-org/erp4us/issues/122#issuecomment-7336715050), subject to the live proof below.** The operator needs to answer three distinct questions: which expected services are present, which applications are ready, and what bounded diagnostic events explain a failure. The [application observation adapter](../adr/0008-preview-application-observation.md) remains available independently.

## Runtime observations

The inventory covers three long-running services in one operator-selected project: Master Data, Manufacturing and Article Relay. A stopped Manufacturing container is **present, exited** even if its HTTP probe is unreachable. A missing service is **absent** only after a fresh, complete scan found no matching container. After 30 seconds the scan is **stale**, and a missing, invalid or failed scan is **unavailable**. Do not turn a broker or heartbeat observation into a runtime fact. A healthy container in a second Compose project and a one-shot database initializer do not count.

The [host observer](../../scripts/observe-preview-runtime.py) is an opt-in Linux host process. It uses the operator's existing Docker access via a local Unix socket and has no listener or command channel. A bounded `docker ps` checks the project and service labels, excludes one-shots and rejects ambiguous or unsupported states. The artifact has no container IDs, commands, paths or environment values.

The observer atomically replaces `observation-v1.json` in a dedicated host-owned directory. Its fields are `version: 1`, the fixed `project`, `observed_at_unix_ms`, the three `services` or null on a failed scan, and `logs` or null on a failed log read. The log window has a random `generation`, the `first` retained sequence and ordered `records`. Only Diagnostics receives the directory, read-only. The API validates the project, version, shape, clock and bounds against its own fixed settings. Clients cannot select another project, path or container. No Docker socket, proxy or elevated group is assigned to an application container.

The [HTTP view](../../contracts/openapi/diagnostics-runtime-preview-v1.yaml) requires `platform.runtime.read`. The Administration page shows expiry independently of application readiness.

## Diagnostic logs

Only exact, version-marked diagnostic lines are accepted: Manufacturing listening and planning store read failure, and Article Relay broker connected and delivery delayed. The observer retains just Docker's observed UTC timestamp, the fixed service key, severity and code. Free-form, oversized, unknown or malformed lines are discarded before retention. The browser translates the fixed codes.

Each publication trims retained entries to 24 hours or 5 MiB, whichever cap is reached first. The API rechecks age and returns at most 100 records per page. A changed collector generation or expired cursor reports a gap; a bounded-read failure or removed log source cannot silently join two history windows. A signed opaque cursor binds the verified actor, project, direction, position and expiry. Live polling runs while the log view is open. Logs require `platform.logs.read`; neither a tenant administrator nor a health-only monitor gets either new grant implicitly.

## Run and roll back the isolated preview

Use an existing disposable loopback Compose project, with the three observed services running and a Docker logging driver that supports reading timestamped logs. Use the same explicit project name in Compose and the observer; the regular `erp4us` and `erp4us-preview` project names are excluded. Assign the exact platform grants only in that preview's synthetic identity policy. The [test identity fixture](../../tests/integration/identity_fixture.py) provisions distinct synthetic principals when `ERP4US_RUNTIME_DIAGNOSTICS_E2E=1` is set at initialization. The ordinary fixture and default Compose stack require no new grants.

From the repository root, add the observer overlay to the same Compose files you used to start the disposable project:

```sh
export COMPOSE_PROJECT_NAME=erp4us-diagnostics-local
private_dir=$(mktemp -d)
export ERP4US_DIAGNOSTICS_ARTIFACT_DIR="$private_dir/artifacts"
mkdir -m 755 "$ERP4US_DIAGNOSTICS_ARTIFACT_DIR"
docker compose -f compose.yaml -f compose.delivery.yaml -f compose.manufacturing.yaml \
  -f compose.diagnostics.yaml -f compose.diagnostics-observer.yaml up -d diagnostics manufacturing article-relay
python3 scripts/observe-preview-runtime.py --project "$COMPOSE_PROJECT_NAME" \
  --directory "$ERP4US_DIAGNOSTICS_ARTIFACT_DIR"
```

The private parent keeps other host users from traversing it; the mounted child must be readable by the unprivileged Diagnostics user. The observer requires a dedicated, operator-owned directory not writable by others. It accepts a host-local `DOCKER_HOST` Unix socket or uses `/var/run/docker.sock`. It removes the published file on an orderly stop; after an abrupt stop, Diagnostics expires the report and the operator can clean up the private directory. Roll back by stopping the observer and recreating the three services without the observer overlay. Application readiness, JetStream counters and heartbeat are still available.

## Restart is a separate decision

**First delivery:** an authorized operator still restarts services through existing host tools; Diagnostics shows the observed exit and recovery. This keeps the new UI and read path incapable of changing the host. It works on a one-machine deployment without requiring a deployment controller or additional daemon with command ingress.

If operators later need an in-app restart, review a **separate opt-in host execution boundary**, not a feature of the read-only observer. Candidate requirements: a distinct verified platform operation grant, an explicit confirmation bound to an allowlisted service key and the fixed local project, rate limits, an idempotent operation reference, minimal audit, and a maximum of one narrowly scoped restart. The implementation must reject arbitrary container IDs, user flags, commands, paths and targets; it must not allow deploy, recreate, scale, network or secret operations. Changes to stateful or identity infrastructure need separate review rather than an implicitly broad `restart` permission. A command acknowledgement would not stand in for recovery; only the observed runtime and application status show it. The first design has **no restart endpoint, queue, grant assignment or UI action**.

## Proof before activation

- Confirm the artifact reports an existing stopped container, a removed expected container, collector failure and stale results distinctly. A foreign project, unlisted service and one-shot job never appear. Prove independent app-readiness and runtime transitions.
- Start the log view and capture a historical and a later real diagnostic code. Check cursor expiry, retained window, unavailable state and bounded use under burst load. Inject synthetic secret, payload and malformed/oversized canaries; none reaches retained data, API or UI.
- Deny wrong-audience tokens, missing platform grants and tenant-only access; reject unsupported target selectors. Prove health still works without an observer. No security-critical authority is derived from UI visibility or the presence of a host file.
- The [Compose test](../../tests/integration/runtime_diagnostics.py) and [live browser test](../../ui/tests/diagnostics-observer.spec.ts) run in the existing Compose CI job. The [fixture browser test](../../ui/tests/diagnostics-preview.spec.ts) only verifies client behavior. If the live proof fails, leave the observer overlay and the new grants unconfigured.
