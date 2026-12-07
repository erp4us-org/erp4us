# Promote development backend images to GHCR

The [manual workflow](../../../.github/workflows/promote-backend-runtime.yml)
promotes seven Linux amd64 backend roles and, when independently qualified
and reviewed, the optional Registry image. It uses the repository-owned
[GHCR role map](destinations.json). The [#294 offline handoff](../runtime-promotion.md)
remains a historical backend/UI proof. Workspace UI, Platform intake, official
releases, release tags and deployment have separate owners and gates.

## Candidate for the demonstrator (#318)

[Canonical backend CI, run 47836778240, attempt 1](https://github.com/erp4us-org/erp4us/actions/runs/47836778240/attempts/1)
passed at `ca5dd67427c47979666f21918966fcad0c78661d`. The
[promotion pin](review.json) selects the
[seven-role runtime ZIP](https://github.com/erp4us-org/erp4us/actions/runs/47836778240/artifacts/16068847094)
and the [optional Registry ZIP](https://github.com/erp4us-org/erp4us/actions/runs/47836778240/artifacts/16066669325)
from that same attempt. Registry expires first, on **2026-12-14 at 14:05:27 UTC**.

Local preflight verified the original ZIPs, archived image and evidence
hashes, and re-scanned all eight exact manifests with the existing Trivy gate.
The SHA-256 of its `handoff.json` is
`sha256:1487ac1c9e17e9b2b3fd63c1efc86933888904fc15abb1d53599ea02db25bfe8`.
Compare this with the hosted read-only dispatch before approving publication.
These are expected Linux amd64 manifest digests for
`ghcr.io/erp4us-org/erp4us-runtime-<role>`; a new publication receipt must
confirm registry readback before they can be used as product pins.

| Role | Expected manifest digest |
|---|---|
| `article-delivery` | `sha256:7cdb74e0c2db2d9ea886862d93d49d55b12f8ee9c5ae5ce389e6f9b19377e8c2` |
| `diagnostics` | `sha256:4f4b3f0e2a52b1893e653c2e3c0246fca89bd471d7fd5e9912762d5f48e923d7` |
| `inventory` | `sha256:0741b0391466794268a6419834f50904e28e0b5b056fd1b01b106cdf5e2adc3f` |
| `manufacturing` | `sha256:8489b68a995b90b45726372bc696f37ea826f110276cd49e34d16bda6f75029b` |
| `master-data` | `sha256:d533165c40f88f1f3e23825c2f2ee4a535c73e0457174105c83d5f0b8e489fb0` |
| `procurement` | `sha256:3e6ad81c959731538f984b34dcf792676304a53c48a544702788bb1fb7bd023f` |
| `sales` | `sha256:c5063a1ad6fff96992f863359d4ab215e05be3e4b00255039fac63cb75007207` |
| `registry` (optional) | `sha256:de3d22f4d7a9dc7d6e40b1c39c5f512d3399cad31f66410a768ab06cfe007094` |

| Scope | Evidence at the candidate revision |
|---|---|
| NovaMotion [#311](https://github.com/erp4us-org/erp4us/pull/311) | [Compose seeds and replays v1](https://github.com/erp4us-org/erp4us/actions/runs/47836778240/job/146692301109#step:31:1) with the same-run backend images. This covers the synthetic order and purchasing scenario, not the full [#152](https://github.com/erp4us-org/erp4us/issues/152) acceptance. |
| Preview identity | [Compose OIDC](https://github.com/erp4us-org/erp4us/actions/runs/47836778240/job/146692301086) verified provenance, pulled the [pinned Keycloak digest](../../../infrastructure/preview-identity-image.json) and passed real browser sign-in, receiving and the exact-image scan. The [anonymous pull evidence](https://github.com/erp4us-org/erp4us/issues/303#issuecomment-7476118317) applies to that identical digest from its own producer. |
| Optional Registry [#315](https://github.com/erp4us-org/erp4us/pull/315) | [Exact image scan and isolated startup smoke](https://github.com/erp4us-org/erp4us/actions/runs/47836778240/job/146689779766); [trusted HTTPS integration against a synthetic provider](https://github.com/erp4us-org/erp4us/actions/runs/47836778240/job/146689699874#step:9:1). No upstream model call was qualified. |
| Diagnostics [#317](https://github.com/erp4us-org/erp4us/pull/317) | [Diagnostics image build and scan](https://github.com/erp4us-org/erp4us/actions/runs/47836778240/job/146689780008) and [owner tests](https://github.com/erp4us-org/erp4us/actions/runs/47836778240/job/146689699874) cover the included fail-closed restart boundary. A real host restart still requires the separate Platform adapter. |

[UI #89](https://github.com/erp4us-org/erp4us-ui/issues/89) owns verifying and
updating the Workspace compatibility pin to this backend revision. Keep the
previous reviewed combination until both producer receipts and the compatible
UI pin are available. [Platform #81](https://github.com/erp4us-org/erp4us-platform/issues/81)
owns the joint clean-host pull-only proof, including independent store image
qualification. Optional Registry remains separate from the AI-off profile.

## Previous publication for #301

[Backend CI run 47748891517, attempt 1](https://github.com/erp4us-org/erp4us/actions/runs/47748891517/attempts/1)
passed at `21b1b57d5a4d6fa2bff66930161309b688ffc884`. This matches the backend
pin in the [reviewed Workspace UI workflow](https://github.com/erp4us-org/erp4us-ui/blob/46f9655255306191cf1989b3cedf2d636c6c326b/.github/workflows/backend-compatibility.yml).
Matching source pins do not prove that the exact published digest set runs together.
The [historical review](https://github.com/erp4us-org/erp4us/blob/e9125cd1f0cc8a954e5404e45aa8009646fa2c8a/docs/development/promotion-301/review.json)
pinned the final backend ZIP and separate Registry ZIP. The preflight over
the original ZIPs produced:

```text
sha256:6c26ed67d5825452a2316cfd58a3bbeaffd9a2cbcd223ee45d2f6dcf1720f904
```

This is the SHA-256 of `handoff.json`, containing source/artifact identities,
the platform manifest and config per role, evidence hashes and **expected**
pull references. It is not a publication receipt.

[Publication run 47769038130, attempt 1](https://github.com/erp4us-org/erp4us/actions/runs/47769038130/attempts/1)
verified immutable registry readback for all eight roles in
[receipt 16037727936](https://github.com/erp4us-org/erp4us/actions/runs/47769038130/artifacts/16037727936)
(ZIP `sha256:0fcd9a18034d437553de40df3db6c5b6c9f5a44c68ca0fdf540d1e32e0b29cb2`).
Those published references qualify the earlier backend source only.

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
