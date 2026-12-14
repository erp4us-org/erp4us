# Offline runtime candidate promotion handoff

The operator can verify eight exact Linux amd64 runtime images for review:
the seven [backend candidates](backend-runtime-candidates.md) and the static
Workspace UI from [UI #68](https://github.com/erp4us-org/erp4us-ui/pull/68).
The result is a machine-readable record for a later protected promotion.
The verifier has no network client, registry access or image build step.
Its eight role names match the application roles in the reviewed
[Platform restricted profile](https://github.com/erp4us-org/erp4us-platform/blob/22ad1c7c13cca0eea38c4f6916b0834db3edb2f5/infrastructure/alpha/restricted-compose.json).

The first input for [#294](https://github.com/erp4us-org/erp4us/issues/294)
uses [backend run 47722895378, attempt 1](https://github.com/erp4us-org/erp4us/actions/runs/47722895378/attempts/1)
and [UI run 47722905808, attempt 1](https://github.com/erp4us-org/erp4us-ui/actions/runs/47722905808/attempts/1).
The checked-in [review inputs](promotion-294/review.json) pin the Actions
artifact IDs and ZIP digests. The [verified handoff](promotion-294/handoff.json)
records all eight image identities; it remains a historical record after the
first artifact expires on 2026-12-14 at 00:45:47 UTC. The
[destination map](promotion-294/destinations.json) uses reserved `.invalid`
repositories for the offline proof; actual package names and publication
require separate approval.

For the separately approved backend publisher, including its GHCR destination
map and independent optional Registry candidate, see [#301](promotion-301/README.md).

**Scope:** Registry, including the optional intent pilot in
[#290](https://github.com/erp4us-org/erp4us/issues/290) /
[#295](https://github.com/erp4us-org/erp4us/pull/295), has no qualified image
in these artifacts and is recorded as excluded. Identity and infrastructure
images have their own qualification. The UI workflow rehearsed against its
[own backend pin](https://github.com/erp4us-org/erp4us-ui/blob/29f8f1d5c02dbf3efb8b97cff8ee3645f5592459/.github/workflows/backend-compatibility.yml);
this pairing does not establish integration of the exact eight images.
Coordinate compatibility, the missing Registry role and clean-host pull-only
intake through [Platform #68](https://github.com/erp4us-org/erp4us-platform/issues/68),
[UI #68](https://github.com/erp4us-org/erp4us-ui/pull/68) and
[#144](https://github.com/erp4us-org/erp4us/issues/144).

## Review, collect and verify

1. Review the verifier revision and the two canonical main producer workflows
   at their reviewed source commits. Review both exact attempts and final
   artifact identities independently of the downloaded bundles. For a new
   pair, prepare a review JSON with the same version and fields as the example.
   `run_id`, `run_attempt` and `artifact_id` are positive integers; `commit`
   is the full Git SHA, and `event` is `schedule`, `workflow_dispatch` or a
   legacy `push` for Backend (`push` or `workflow_dispatch` for the pinned
   Workspace producer). The `artifact_digest` is the Actions `sha256:` digest
   of the original ZIP.
   Use **Re-run all jobs** if a new attempt is needed: the verifier requires
   the qualification jobs from the selected attempt, even if GitHub reports
   overall success after a partial rerun.
2. Obtain the destination map independently from the producer artifacts.
   Review one distinct fully qualified, untagged and undigested repository
   per role. Pin that exact JSON file's byte digest (`sha256sum`, with a
   `sha256:` prefix) as `destinations_digest` in the same review. The review
   file and destination map are trusted inputs from the operator's review
   process. Hashes bind their contents; they do not authenticate the reviewer
   or grant package permissions.
3. Use a private working directory in `$TMPDIR`. From the repository root,
   save public Actions metadata and the original ZIP for each reviewed ID.
   This acquisition step uses Bash, read-only `gh api` and `jq`; the
   verification step uses Python 3.11+ and can run disconnected. Do not
   substitute ZIPs downloaded by name or repackage extracted files.

   ```bash
   set -euo pipefail
   umask 077
   inputs=$(mktemp -d "${TMPDIR:-/tmp}/runtime-promotion.XXXXXX")
   review=docs/development/promotion-294/review.json
   destinations=docs/development/promotion-294/destinations.json
   for kind in backend ui; do
     case "$kind" in
       backend) repo=erp4us-org/erp4us ;;
       ui) repo=erp4us-org/erp4us-ui ;;
     esac
     run=$(jq -er --arg kind "$kind" '.[$kind].run_id' "$review")
     attempt=$(jq -er --arg kind "$kind" '.[$kind].run_attempt' "$review")
     id=$(jq -er --arg kind "$kind" '.[$kind].artifact_id' "$review")
     api="repos/$repo/actions"
     gh api "$api/runs/$run/attempts/$attempt" > "$inputs/$kind-run.json"
     gh api --paginate "$api/runs/$run/attempts/$attempt/jobs" \
       | jq -s '[.[].jobs[]]' > "$inputs/$kind-jobs.json"
     gh api "$api/artifacts/$id" > "$inputs/$kind-artifact.json"
     gh api "$api/artifacts/$id/zip" > "$inputs/$kind.zip"
   done
   python3 scripts/quality/runtime-promotion.py \
     --review "$review" --destinations "$destinations" --inputs "$inputs" \
     --output "$inputs/handoff.json"
   sha256sum "$inputs/handoff.json"
   ```

   Save the review files, original ZIPs, metadata snapshots and resulting
   handoff in the approved evidence store for the later review. The
   verifier checks the local UTC clock against the artifact expiration;
   continued possession of ZIP bytes does not extend eligibility. Refresh
   the Actions snapshots immediately before any later promotion to check
   continued availability and run status. A failed, deleted or expired
   input requires a new reviewed identity, never an automatic substitution.

## Handoff contract and publication boundary

`handoff.json` v1 has disposition `preflight-only`. `artifacts` records each
producer, successful job IDs, exact source/run/attempt, final ZIP ID/name/digest
and expiry. In `source`, run and attempt IDs are decimal strings, matching the
backend receipt format. Each image points to its artifact and relative OCI tar path,
records the exact platform, OCI image manifest and config digests, and
checksums its original evidence files (`sha256` values are lowercase hex).
It also records the reviewed destination and the **expected** immutable
reference there. No lookup is made at that destination. The backend index
checksum is at `artifacts.backend.candidate_index_sha256`. The original ZIPs
hold the evidence bytes; the handoff does not replace them. The BuildKit
statements are unsigned and the Trivy result applies at qualification time.
Invalid inputs exit nonzero before writing a handoff; an existing output
path is never replaced.

For a **separately approved** publication, a maintainer must:

1. Supply a reviewed real destination map and approve the new handoff's
   digest, exact source archive IDs, platform manifest/config pairs, package
   repositories and current digest-specific advisory evidence. Use a
   protected operator job restricted to those repositories and the reviewed
   verifier revision. Keep publish access out of producer CI and PR jobs.
2. Re-run the preflight with fresh metadata and compare the resulting
   handoff to the approved digest. Transfer the selected Linux amd64
   manifest and its existing config and layers using a digest-preserving
   copier that fails on rewriting. No rebuild, media conversion, recompression,
   or replacement of an existing release reference. Archive evidence and any
   separately approved registry attestations must remain bound to that
   original platform digest.
3. Fetch each destination **by the expected platform manifest digest**.
   Hash the raw manifest, compare its config descriptor and hash the fetched
   raw config; require both digests to match the handoff. Record the verified
   references, evidence checksums and protected promotion run in a separate
   receipt. Offer nothing to Platform until all eight match. On partial
   transfer, an unsupported copy or any mismatch, reject the intake and keep
   the last reviewed digest set. Registry copies across packages are not
   atomic; do not delete older digests to undo an incomplete attempt.

Platform owns the later compatibility, pull-only smoke and upgrade/recovery
proof. Selecting the previous reviewed digest set is a distribution rollback
only; reverting running binaries after schema changes requires compatibility
evidence or a separately approved backup restore. This handoff is neither a
deployment input nor approval for a release, tag, or deployment.
