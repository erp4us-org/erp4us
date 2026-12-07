# Optional Registry runtime candidate

The Linux amd64 Registry image packages the existing observer registry and
its [optional workspace goal pilot](workspace-intent-pilot.md) for
[#296](https://github.com/erp4us-org/erp4us/issues/296). It has a pinned
Rust builder, locked Cargo build and pinned Debian slim runtime, with the
Registry executable running as `10001:10001`. It is independent of the
[seven-image business bundle](backend-runtime-candidates.md) and its
[promotion preflight](runtime-promotion.md).

## Synthetic startup and image checks

An operator needs an issuer JWKS, identity policy and observer approval as
described in the [Registry runbook](observer-registry.md), even with the
workspace pilot off. Set `ERP4US_REGISTRY_PORT` and provide an explicit
`ERP4US_REGISTRY_MONGO_URI` for Registry's own database. For observer
operations use a replica set and database-local credentials. Registry logs
startup and serves `GET /health/live` (204) on literal IPv4 loopback.
Liveness checks the process; it does not prove MongoDB, owner or model
readiness. Use the same namespace for the probe. Stop with `SIGINT` for the
binary's graceful shutdown path.

The pilot is off unless `ERP4US_WORKSPACE_INTENT_CONFIG` points to a mounted
file. Mount the operator config, identity inputs and optional local model
secret read-only and readable by UID 10001. A scoped Article reader needs
`master-data.article.read`; the privileged model health read uses the separate
`platform.health.read` grant. Provide explicit Master Data and Inventory
loopback sockets for the owner GETs and, if enabled, a literal loopback socket
for a synthetic provider that makes no upstream requests. Never mount or
forward a real model credential for this proof.

From a clean checkout, on a disposable Linux amd64 Docker host with Compose,
Bash, Python 3, OpenSSL and jq:

```bash
revision=$(git rev-parse HEAD)
docker buildx build --load --platform linux/amd64 \
  --build-arg "SOURCE_DATE_EPOCH=$(git show -s --format=%ct "$revision")" \
  --label "org.opencontainers.image.revision=$revision" \
  -f services/registry/Dockerfile -t erp4us-ci-registry:latest .
# Set these only if your runner hasn't assigned them:
export COMPOSE_PROJECT_NAME="${COMPOSE_PROJECT_NAME:-registry-image-test}"
export TMPDIR="${TMPDIR:-/tmp}"
bash tests/integration/registry_image.sh
```

The harness seeds only synthetic fixtures into disposable named volumes and
uses no published ports. Registry and its fixture driver share a network
namespace with only loopback. The harness verifies a healthy startup with
no workspace configuration, deterministic-only operation, scoped authorized
evidence over an owner GET, unauthenticated and cross-scope denial,
oversized request rejection, authenticated local model classification,
per-request opt-out, provider outage and model quota exhaustion, owner
outage, and startup refusal for a non-loopback owner address. It inspects
the image user, read-only filesystem and config volume, dropped capabilities,
and 256 MiB / one CPU / 64 PID container limits. The harness tears down its
project with `docker compose down --volumes` on exit.

Image tests use HTTP fixtures and a syntactically valid MongoDB URI with no
listener. Registry's client connects lazily; this is sufficient for the
workspace and liveness paths. The existing CI source integration
(`workspace_intent.py` and `observer_registry.py`) supplies real scoped owners
and MongoDB replica sets. The image harness confirms that only owner GETs
were issued and checks that the original scope and bearer reach the owner,
while the model receives only its own synthetic bearer and no verified scope.

## Exact evidence and Platform prerequisite

The `registry-image` job in [CI](../../.github/workflows/ci.yml) builds only
Registry using the shared image action. The build normalizes runtime-layer
timestamps to the tested commit time. The job loads the exact amd64 OCI
subject, checks the revision label, entrypoint, non-root user and executable
permissions, and runs the existing fixable HIGH/CRITICAL Trivy gate and the
synthetic smoke. The SBOM and BuildKit provenance identify the exact platform
manifest. Independent builds need not have identical attestation timestamps.
`quality-gate` requires the Registry job whenever Rust checks are selected.

`image-evidence-registry-linux-amd64` is unsigned CI evidence, including on
PRs, where `source-commit.txt` identifies the tested merge tree. For candidate
intake use only `registry-runtime-linux-amd64-<sha>-<attempt>` from a reviewed,
successful canonical `main` push or `main` dispatch and confirm both
`registry-image` and `quality-gate` passed in that exact attempt. Use the
[existing run identity procedure](backend-runtime-candidates.md#verify-and-consume-an-attempt)
with these job and artifact names. Download the artifact to `$TMPDIR`; with
the `GITHUB_*` variables populated from the independently checked run, use
`python3 scripts/quality/runtime-candidate.py verify-optional <download-directory> registry`.
This verifies the exact OCI bytes, revision, attached SBOM and provenance,
scan, and receipt against the reviewed run. These artifacts expire after
seven days. If a partial rerun inherited a job, use **Re-run all jobs** for
a fresh attempt. No registry publication or deployment is part of this flow.

[Platform #68](https://github.com/erp4us-org/erp4us-platform/issues/68) is the
linked intake prerequisite: an optional pilot profile needs reviewed isolated
network-namespace wiring for Registry, ingress and the owner sockets, and
verified no-upstream enforcement for any synthetic model. A Compose bridge
hostname is not a literal loopback address. Keep the pilot absent from the
default profile. Roll back by stopping the optional service or removing the
workspace config and recreating Registry; image qualification does not change
the Registry store or authorize observer activation, owner writes, remote
model routing or deployment.
