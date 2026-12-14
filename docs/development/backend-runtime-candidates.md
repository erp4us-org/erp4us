# Backend runtime OCI candidates

An operator reviewing an alpha combination can obtain all seven backend OCI
archives from one successful CI attempt: Master Data, Manufacturing, Sales,
Inventory, Procurement, Diagnostics and Article Delivery. This is the backend
archive input for [#292](https://github.com/erp4us-org/erp4us/issues/292);
distribution approval and publication remain under
[#144](https://github.com/erp4us-org/erp4us/issues/144).

## What qualifies

The [CI workflow](../../.github/workflows/ci.yml) produces each Linux amd64 image
once, with BuildKit provenance and an SPDX SBOM. The matrix loads the selected
manifest, verifies its revision and service configuration, and scans that
runtime with the existing Trivy policy (no fixable HIGH or CRITICAL findings).
The Compose lanes use separate Docker transfers from that exact attempt.
The candidate job verifies the current attempt's `quality-gate` output and
reuses the original OCI bytes. The three opt-in Automation matrix entries
produce test-only Docker transfers and never stage backend candidate inputs.

The producer runs only on the nightly schedule and manual dispatches on `main`
of `erp4us-org/erp4us`. PRs, merge groups, ordinary pushes and other refs
cannot stage or upload candidate bundles. The producer
has repository read access and uses Actions artifacts; it has no registry
publication, OIDC signing or release permissions.

| Artifact | Retention | Purpose |
|---|---:|---|
| `compose-image-<role>-<sha>-<attempt>` | 2 days | Same-attempt runtime transfer |
| `compose-proof-<variant>-<sha>-<attempt>` | 2 days | Same-attempt Automation proof transfer |
| `image-evidence-<role>-linux-<arch>[-<attempt>]` | 7 days | Standalone unsigned BuildKit evidence; attempt suffix for the Compose matrix |
| `backend-runtime-input-<attempt>-<role>` | 2 days | Main-only staging; can exist even if later gates fail |
| `backend-runtime-input-<attempt>-diagnostics-reused` | 2 days | Main-only staging for an already built Diagnostics archive |
| `backend-runtime-linux-amd64-<sha>-<attempt>` | 7 days | Complete bundle after the gate |

Use the final bundle only. A partial Actions rerun may inherit successful jobs
from an earlier attempt, but cannot package their inputs. Use **Re-run all
jobs** for an exact new attempt at the same commit, including after staging
expiry. The launch and scan evidence apply at qualification time; they are
not a promise about later advisories. BuildKit cache hits are permitted within
fallback builds, and every selected image is scanned again.

### Standard Diagnostics reuse (#499)

The standard Linux amd64 Diagnostics row on canonical main can skip BuildKit
when a recent successful main nightly or dispatch already qualified matching
build inputs. It looks at the five latest successful main runs per full event.
A source must be in the selected commit's history and have same-attempt successful
Diagnostics, `compose`, `quality-gate` and `backend-runtime-candidate` jobs.
The selector verifies the fresh-build staging ZIP by immutable Actions ID and
SHA-256, its creation and expiry, the role receipt, and the loaded platform
manifest. It uses the two-day original staging window; a reused staging
artifact cannot renew it.

The Dockerfiles use workspace-root `COPY . .`, including the Cargo Chef
planner. The [input comparison](../../scripts/quality/runtime_inputs.py)
conservatively hashes each root admitted by the audited `.dockerignore` plus
the CI recipes. This covers the Dockerfiles and pinned Rust and Debian bases,
the Rust toolchain, workspace/lockfile, pinned SDK revision, local transitive
and patched crates, and CI's Buildx/BuildKit pins and build arguments.
Documentation outside that context can match. Runtime manifests resolve
Identity and Messaging from the pinned Git SDK. For historical revisions
with the retired snapshots, the input comparison skips those two exact
subtrees only when their audited rules are last in `.dockerignore`.
Removing those rules with the snapshots invalidates reuse across the
retirement; the next eligible main build seeds a new input.
Changing another service's source still invalidates Diagnostics: Cargo Chef
discovers targets across the workspace, and both planner and build stages
copy the workspace context. A future per-role split must account for all
workspace manifests and target discovery, local/transitive and patched
sources (including any compile-time file reads), and distinct proof build
arguments; package names or the lockfile alone do not prove that closure.
Unknown context patterns and Dockerfile-specific ignore files fail closed.
The standard row uses no proof flags or `SOURCE_DATE_EPOCH`. The revision
label stays on the original image, and its newer selection is recorded
separately. Mutable upstream package indexes are not used to infer that a new
build would be bit-for-bit reproducible.

Missing, expired, changed, unreadable or unverifiable evidence uses the normal
build and scan. A hit still performs the native runtime checks and a fresh
Trivy scan; a failed current scan blocks qualification. Compose loads the
unchanged Diagnostics OCI archive in the current attempt, verifies its
platform manifest and uses it in the existing lanes. Other roles, opt-in
proof images and isolated benchmark dispatches keep their existing build
path. A first full main run after changing the build
recipe seeds a new eligible input.

## Verify and consume an attempt

Choose a reviewed run ID and attempt. From a checkout at its exact `head_sha`,
verify the metadata against GitHub independently of the downloaded receipt.
The following uses Bash, `gh`, `jq` and Python 3.11+:

```bash
set -euo pipefail
repo=erp4us-org/erp4us
run_id='<reviewed run ID>'
attempt='<reviewed attempt number>'
api="repos/$repo/actions/runs/$run_id/attempts/$attempt"
run=$(gh api "$api")
jq -e --arg repo "$repo" --arg attempt "$attempt" --arg run_id "$run_id" '
  (.id | tostring) == $run_id and (.run_attempt | tostring) == $attempt
  and .path == ".github/workflows/ci.yml"
  and .head_repository.full_name == $repo and .head_branch == "main"
  and (.event == "schedule" or .event == "workflow_dispatch" or .event == "push")
  and .status == "completed" and .conclusion == "success"
' <<< "$run" >/dev/null
sha=$(jq -er .head_sha <<< "$run")
gh api --paginate "$api/jobs" | jq -es --arg sha "$sha" --arg run "$run_id" --arg attempt "$attempt" '
  [.[].jobs[]] as $jobs
  | all("compose", "quality-gate", "backend-runtime-candidate";
      . as $name | [$jobs[] | select(.name == $name)] as $matches
      | ($matches | length) == 1
      and ($matches[0] | .status == "completed" and .conclusion == "success"
        and .head_sha == $sha and (.run_id | tostring) == $run
        and (.run_attempt | tostring) == $attempt))
' >/dev/null
test "$(git rev-parse HEAD)" = "$sha"
bundle=$(mktemp -d)
gh run download "$run_id" --repo "$repo" --dir "$bundle" \
  --name "backend-runtime-linux-amd64-$sha-$attempt"
GITHUB_REPOSITORY="$repo" GITHUB_REF=refs/heads/main \
GITHUB_EVENT_NAME="$(jq -er .event <<< "$run")" GITHUB_SHA="$sha" \
GITHUB_RUN_ID="$run_id" GITHUB_RUN_ATTEMPT="$attempt" \
  python3 scripts/quality/runtime-candidate.py verify "$bundle"
```

The `push` check preserves verification of historical candidates; current
main pushes do not produce candidates.

`candidate.json` schema version 1 records the repository, ref, event, commit,
run ID and attempt (`run_id` and `run_attempt` are decimal strings). Its `images`
list is sorted by role. Each entry repeats the source identity and records
`platform`, the OCI platform `manifest_digest`, `config_digest`, and `sha256`
(filename to lowercase hex checksum). In `<role>/`, `receipt.json` repeats
that entry. The checksummed files are `image.oci.tar`, `image-digest.txt`,
`source-commit.txt`, `provenance.intoto.json`, `sbom.spdx.intoto.json` and
`trivy.json`. Provenance and SBOM are unsigned statements about the exact
platform manifest. The scan is bound to the archived image identity and
uncompressed layer IDs. The source revision and role are checked in the
digest-addressed OCI config. The platform manifest digest is distinct from
the containing OCI index, config and tar checksums.

A bundle with producer reuse uses schema version 2. Only the reused entry
adds `selection` (the current qualified run) and `reuse` (original staging
artifact ID and digest, and the matching build-input digest). Its `source`,
revision label, OCI archive and build attestations still identify the original
build. The scan is from the current attempt. The promotion reader accepts
both bundle versions and derives a reused image's development tag from its
original build source.

For schema 1 and schema 2 consumer coordination, see
[Platform #185](https://github.com/erp4us-org/erp4us-platform/issues/185) and
[Platform #186](https://github.com/erp4us-org/erp4us-platform/pull/186).
The context reduction does not change receipt fields or attribution. A
producer reuse rehearsal does not qualify a published receipt for Platform.

For isolated inspection, a Docker Engine with a containerd image store can
load `<role>/image.oci.tar` with `docker image load --platform linux/amd64
--input <archive>`. Use a disposable daemon or one with no conflicting
`erp4us-ci-<role>:latest` local tags. These archives can exercise a local
candidate; Platform's pull-only intake also needs independently verified
registry references.

## Reviewed development promotion

For an offline verification of a reviewed backend and UI pair, see the
[runtime promotion handoff](runtime-promotion.md).

The [manual backend development promotion](promotion-301/README.md) consumes
an explicit reviewed tuple
`(repository, CI workflow, run ID, attempt, source SHA, bundle artifact ID,
bundle artifact digest)` plus the expected roles and approved destination
repositories. Reviewers verify the exact successful attempt and the entire
bundle, and approve a current digest-specific scan before permitting a push.
If a later candidate proposes an unchanged digest, review its resolved build
and dependency closure (including SDK, lockfile, toolchain, Dockerfile and
base image inputs) and independently verify the reused digest and current
scan. Identical source paths, cache hits or matching tags alone are insufficient.

The output per role is an immutable `repository@sha256:…` reference,
the exact source SHA and producer/promotion run attempts, and digest-specific
provenance, SBOM and scan identifiers/checksums. A registry pull-back must
match the original Linux amd64 manifest and config before these results can
be handed to Platform. Publish only after explicit maintainer approval using
separate narrowly scoped credentials. Preserve earlier digests; if a check
fails, reject that intake and keep the last reviewed combination. The archive
producer does not implement registry promotion or release signing.

Coordinate intake and the development update plan through
[Platform #68](https://github.com/erp4us-org/erp4us-platform/issues/68),
[Platform #73](https://github.com/erp4us-org/erp4us-platform/pull/73),
[Platform #74](https://github.com/erp4us-org/erp4us-platform/issues/74) and
[UI #68](https://github.com/erp4us-org/erp4us-ui/pull/68). A backend archive
does not qualify an assembled platform, official release or deployed capability.
