# Promote development backend images to GHCR

The [manual workflow](../../../.github/workflows/promote-backend-runtime.yml)
promotes seven Linux amd64 backend roles and, when independently qualified
and reviewed, the optional Registry image. It uses the repository-owned
[GHCR role map](destinations.json). The [#294 offline handoff](../runtime-promotion.md)
remains a historical backend/UI proof. Workspace UI, Platform intake, official
releases, release tags and deployment have separate owners and gates.

## Reviewed candidate for #301

[Backend CI run 47748891517, attempt 1](https://github.com/erp4us-org/erp4us/actions/runs/47748891517/attempts/1)
passed at `21b1b57d5a4d6fa2bff66930161309b688ffc884`. This matches the backend
pin in the [reviewed Workspace UI workflow](https://github.com/erp4us-org/erp4us-ui/blob/46f9655255306191cf1989b3cedf2d636c6c326b/.github/workflows/backend-compatibility.yml).
Matching source pins do not prove that the exact published digest set runs together.
The [review](review.json) pins the final backend ZIP and the separate Registry
ZIP by artifact ID and SHA-256. Registry expires first, on
**2026-12-14 at 04:27:26 UTC**. The preflight over the original ZIPs produced:

```text
sha256:6c26ed67d5825452a2316cfd58a3bbeaffd9a2cbcd223ee45d2f6dcf1720f904
```

This is the SHA-256 of `handoff.json`, containing source/artifact identities,
the platform manifest and config per role, evidence hashes and **expected**
pull references. It is not a publication receipt.

## Operator procedure

1. Review the destination map, the exact source run and producer jobs, and the
   promotion workflow on the PR. Require the existing CI and DCO gates before
   merging. The publisher runs by manual dispatch on canonical `main` only.
   The maintainer/orchestrator handles both dispatches after merge.
2. Dispatch `promote-backend-runtime.yml` on `main` with `publish=false`
   (default). The read-only job verifies artifact metadata, ZIP bytes,
   all archive blobs needed by the selected manifests and producer evidence.
   It scans the single-manifest OCI layouts using the existing Trivy gate
   (no fixable HIGH/CRITICAL findings). Review the handoff and reports in
   `backend-promotion-qualification-<attempt>` and the SHA-256 in the summary.
   The rehearsal does not access the destination packages.
3. Dispatch again on the reviewed `main` workflow revision with `publish=true`
   and `approved_handoff=sha256:<reviewed handoff SHA-256>`. The workflow
   requires a matching handoff and re-runs qualification on the new attempt.
   The publisher independently fetches current producer metadata and verifies
   the original ZIPs again, then compares the handoff and scan evidence
   against that attempt. On rerun, use **Re-run all jobs**. A lost, expired,
   unsuccessful or superseded input needs a new reviewed pin; it is never
   substituted automatically.
4. The publisher is the sole `packages: write` job. It uses the repository
   workflow token with an isolated temporary auth file. Use only these
   dedicated packages; do not grant other writers to their `dev-*` candidate
   tags. Skopeo rejects digest conversion. All tags are checked before the
   first transfer. A tag pointing to a different manifest, or a lookup
   error other than a registry-reported missing manifest/repository, stops
   publication. An already matching tag can be re-verified without writing it.
5. Accept only the completed `backend-promotion-receipt-<attempt>` from the
   successful workflow. Per role, it records the immutable
   `repository@sha256:…` and hashes observed in raw manifest/config readback
   by digest, along with source and promotion identities and evidence hashes.
   Keep it with the qualification artifact (fresh Trivy reports and original
   unsigned BuildKit provenance, SBOM, producer scan and receipts). Preserve
   the Actions evidence outside its retention window using the approved
   evidence store. Send the resulting references and evidence to
   [Platform #68](https://github.com/erp4us-org/erp4us-platform/issues/68) /
   [#81](https://github.com/erp4us-org/erp4us-platform/issues/81) for pull-only
   validation, alongside the separate [UI #81](https://github.com/erp4us-org/erp4us-ui/issues/81)
   publication. Registry remains a separately verified, optional role; image
   publication does not integrate or enable its pilot.

With no reviewed Registry input, omit `registry` from both review and map and
update the reviewed map digest. The receipt then explicitly excludes Registry.
If included, a failure in Registry verification stops the whole promotion.

GHCR writes across roles are not atomic. A failed transfer or readback yields
no completed receipt; leave earlier published digests intact and keep the
last reviewed set. An equal-digest tag permits reproving a partial attempt
with fresh evidence while its inputs are eligible. On a collision or access
failure, investigate the package and token access with the maintainer; do not
overwrite tags, change package visibility, or bypass verification. Platform
owns clean-host intake, joint runtime qualification and any deployment
rollback.
