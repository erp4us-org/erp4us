# Promote development backend images to GHCR

The [manual workflow](../../../.github/workflows/promote-backend-runtime.yml)
promotes seven Linux amd64 backend roles and, when independently qualified
and reviewed, the optional Registry image. It uses the repository-owned
[GHCR role map](destinations.json). The [#294 offline handoff](../runtime-promotion.md)
remains a historical backend/UI proof. Workspace UI, Platform intake, official
releases, release tags and deployment have separate owners and gates.

## Alpha.3 Demo-capable candidate (#471)

[Canonical backend CI, run 48636991501, attempt 1](https://github.com/erp4us-org/erp4us/actions/runs/48636991501/attempts/1)
passed on a `main` push at `4112be9042d7c22f4c669965d150d5b07f636cfd`, including
the merged [scoped Demo owner proof](../alpha3-scoped-demo.md). Both
[Cargo.toml](https://github.com/erp4us-org/erp4us/blob/4112be9042d7c22f4c669965d150d5b07f636cfd/Cargo.toml)
and [Cargo.lock](https://github.com/erp4us-org/erp4us/blob/4112be9042d7c22f4c669965d150d5b07f636cfd/Cargo.lock)
pin identity and messaging to SDK `b726c8774d8e596ab289e45ea41fd1f0a001bdbb`.
The [promotion pin](review.json) records the digests of the original ZIPs:

| Input | Actions artifact | Expires (UTC) |
|---|---|---|
| Seven backend roles | [16453683729](https://github.com/erp4us-org/erp4us/actions/runs/48636991501/artifacts/16453683729) | 2026-12-17 20:39:47 |
| Optional Registry | [16452650748](https://github.com/erp4us-org/erp4us/actions/runs/48636991501/artifacts/16452650748) | 2026-12-17 20:15:47 |

Both dispatches, including final registry readback, must finish before the
Registry ZIP expires. The [seven-role producer](https://github.com/erp4us-org/erp4us/actions/runs/48636991501/job/149495428364)
reused only the OCI inputs from this attempt after its
[quality gate](https://github.com/erp4us-org/erp4us/actions/runs/48636991501/job/149495354719).

Local preflight verified the original ZIPs, archived image and evidence
hashes, and the OCI blobs referenced by all eight manifests.
On 2026-12-10 at 20:42 UTC all eight passed the existing Trivy 0.76.2
re-scan gate (no fixable HIGH or CRITICAL findings).
The SHA-256 of its `handoff.json` is
`sha256:e831abb8400f003d3fa95cb9d34c6099c0aef3bf8eadc416c9038d36e2c71f21`.
Compare this with the hosted read-only dispatch before approving publication.
These are expected Linux amd64 manifest digests for
`ghcr.io/erp4us-org/erp4us-runtime-<role>`, with candidate tag
`dev-4112be9042d7c22f4c669965d150d5b07f636cfd-run-48636991501-1`.
The [successful publication receipt](https://github.com/erp4us-org/erp4us/actions/runs/48648688387/artifacts/16457760726)
records the registry readback for this Alpha.3 selection.

| Role | Expected manifest digest |
|---|---|
| `article-delivery` | `sha256:fadeccb1d39567c886177434bc2e2d6c62d51b65d71507c1227752070edfa4b9` |
| `diagnostics` | `sha256:94ca4e5ae48ad031060b3f4385374f2c85fa44e368776e38f0b726b7e4e6b457` |
| `inventory` | `sha256:5a991a6b3ee25e7807c13b8e9a5109a7c128be3a755ec79844634b65addb4120` |
| `manufacturing` | `sha256:099950a2b5745c4fecc0cd27781638957d4c1fc8aeabfa777f86edc4457a2693` |
| `master-data` | `sha256:30efd13bdde23ca11a1d9d861a845071d592cabf20aecdae764ef992cf830b10` |
| `procurement` | `sha256:08f553b7b9b8b2e86721bdd6dcb104c6d0c14b100a2f2495d1c998c23007e8ba` |
| `sales` | `sha256:93b9c071a997a9f2552265ae7e3bcdd777b72367c9aeae3aa871ef4e535a2c4f` |
| `registry` (optional) | `sha256:8911e6d3ac1e1076d1c3c4001659b487892dc5f2685712c9c8a0a6199c70c6d6` |

| Scope | Evidence at the candidate revision |
|---|---|
| NovaMotion and scoped Demo [#470](https://github.com/erp4us-org/erp4us/pull/470) | [Compose v1 seed/replay](https://github.com/erp4us-org/erp4us/actions/runs/48636991501/job/149477905714#step:32:1) and the [isolated v2 catalog, Automation and Demo owner proof](https://github.com/erp4us-org/erp4us/actions/runs/48636991501/job/149477905714#step:36:1). The latter uses synthetic signed identities and execution-proof builds for Inventory, Manufacturing and Sales; it exercises scoped reads, Sales draft replay, role/tenant/organization and mutation denials, and Diagnostics runtime unavailability without an observation artifact. |
| Preview identity | [Compose OIDC](https://github.com/erp4us-org/erp4us/actions/runs/48636991501/job/149477905941) verified provenance of the [pinned Keycloak digest](../../../infrastructure/preview-identity-image.json), ordinary Preview browser sign-in, receiving, supplier quote authorization and the exact identity image scan. Installed Demo login remains open. |
| Optional Registry | [Exact image scan and isolated startup smoke](https://github.com/erp4us-org/erp4us/actions/runs/48636991501/job/149476027958) and [Rust owner checks](https://github.com/erp4us-org/erp4us/actions/runs/48636991501/job/149475938684) cover the synthetic Workspace exercise, including signed Demo health projections and lifecycle denials. Live upstream model calls are outside this evidence. |

[UI #202](https://github.com/erp4us-org/erp4us-ui/issues/202#issuecomment-7599076172)
tracks the post-integration compatibility pin to this backend source and the
separate Workspace candidate. [Platform #167](https://github.com/erp4us-org/erp4us-platform/issues/167)
tracks the matching immutable Backend/UI pair and pull-only clean install
with real Demo OIDC, scoped denials and retained stop/start. The Backend
owner proof and Platform edge fixture are development evidence. Standard
candidate images do not automatically enable disposable execution proof
features. Optional Registry remains separate from the AI-off profile.

## Earlier backend candidates

The [historical #318 review and preflight](https://github.com/erp4us-org/erp4us/blob/e5db9896d94def41d5c8766c253115cfc76c732a/docs/development/promotion-301/README.md#candidate-for-the-demonstrator-318)
predate the scoped Demo owner proof and are not eligible for #471.

### Previous publication for #301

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

1. Use the reviewed workflow on canonical `main`. For each candidate, record
   the review JSON in the existing tracking issue or evidence record. Use
   the [Alpha.3 review](review.json) as a format example: schema version 1,
   the exact `backend` and optional `registry` source commit, event, run ID,
   attempt, artifact ID and original ZIP digest, and the SHA-256 of the
   canonical [destination map](destinations.json) with the `sha256:` prefix.
   Review the source runs, producer jobs and selected artifacts. No source
   change or CI run is needed solely to select another qualified candidate.
2. The maintainer/orchestrator verifies that every selected ZIP is still
   available and runs the read-only dispatch. `review` is the content of
   the review JSON saved locally as `candidate-review.json`.

   ```sh
   gh workflow run promote-backend-runtime.yml --repo erp4us-org/erp4us \
     --ref main -F review=@candidate-review.json -f publish=false
   ```

   The read-only job verifies artifact metadata, ZIP bytes,
   all archive blobs needed by the selected manifests and producer evidence.
   It scans the single-manifest OCI layouts using the existing Trivy gate
   (no fixable HIGH/CRITICAL findings). Review the handoff and reports in
   `backend-promotion-qualification-<attempt>` and the SHA-256 in the summary.
   The rehearsal does not access the destination packages.
3. Check that the hosted handoff matches the reviewed inputs, verify that
   `main` still contains the reviewed workflow and destination map, and
   explicitly approve the read-only qualification. With the same review JSON
   and `approved_handoff` set to the reviewed SHA-256, dispatch publication:

   ```sh
   gh workflow run promote-backend-runtime.yml --repo erp4us-org/erp4us \
     --ref main -F review=@candidate-review.json -f publish=true \
     -f approved_handoff="$approved_handoff"
   ```

   The workflow requires a matching handoff and re-runs qualification.
   The publisher independently fetches current producer metadata and verifies
   the original ZIPs again, then compares the handoff and scan evidence
   against that attempt. On rerun, use **Re-run all jobs**. A lost, expired,
   unsuccessful or superseded input needs a new reviewed selection; it is never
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
   evidence store. Record the successful promotion run and attempt, receipt
   artifact ID and original ZIP digest in the candidate's existing tracking issue.
   Coordinate pull-only intake through [Platform #81](https://github.com/erp4us-org/erp4us-platform/issues/81)
   alongside the separate [UI #81](https://github.com/erp4us-org/erp4us-ui/issues/81)
   publication. Registry remains a separately verified, optional role; image
   publication does not integrate or enable its pilot.

With no reviewed Registry input, omit `registry` from the review JSON. The
destination map and its digest stay the same; the receipt explicitly excludes Registry.
If included, a failure in Registry verification stops the whole promotion.

GHCR writes across roles are not atomic. A failed transfer or readback yields
no completed receipt; leave earlier published digests intact and keep the
last reviewed set. An equal-digest tag permits reproving a partial attempt
with fresh evidence while its inputs are eligible. On a collision or access
failure, investigate the package and token access with the maintainer; do not
overwrite tags, change package visibility, or bypass verification. Platform
owns clean-host intake, joint runtime qualification and any deployment
rollback.

## Incremental selection (#496)

From a checkout of the reviewed publisher, generate the same dispatch input
from **explicit** canonical CI run and attempt IDs. This read-only command
looks up and validates the artifact ID, ZIP digest and same-attempt jobs.
It does not download the archive, dispatch Actions or access GHCR.

```sh
python3 scripts/quality/promote-backend-runtime.py select \
  --selected "$run" "$attempt" --previous "$earlier_run" "$earlier_attempt" \
  --destinations docs/development/promotion-301/destinations.json \
  > candidate-review.json
```

Omit `--previous` to generate the existing schema 1 review. Add
`--include-registry` to select Registry from the same **current** attempt;
schema 1 and 2 both accept a separately reviewed Registry input as before.
Incremental schema 2 compares two distinct successful canonical `main`
producer revisions (nightly, dispatch or legacy push) within the existing
archive lifetime. Review the generated JSON
and follow the same dry-run and approval procedure above. The dry-run
summary lists the decisions per role. Read-only rehearsals have their
own concurrency slots; all publication dispatches keep the same
serialized writer group.

- CI still builds, scans and tests the currently selected images in its
  own attempt. The publisher checks the older archive only when its
  revision is an ancestor and the tracked build inputs match. The
  conservative fingerprint includes the whole Docker workspace context
  (including `Cargo.lock`, local/transitive sources and Dockerfile pins),
  builder workflow/actions, and scanner/qualification scripts. A changed
  included input or unfamiliar ignore rule selects the fresh images.
- Even with matching inputs, each role must have equivalent OCI
  manifests (including identical layer descriptors) and runtime config
  (including entrypoint, environment and filesystem diff IDs). Only the
  source revision label and non-runtime build timestamps/history, and
  the config descriptor's resulting hash and size, may differ.
  If a role differs, use its current tested digest. If supplied older
  evidence is missing, expired or untrusted, verification fails; review
  the current-only selection and rehearse it under schema 1.
- In schema 2 the receipt's `candidate_selection` binds the current
  qualified revision, original review identity, matching inputs digest
  when applicable, and each role's current tested manifest and reuse
  decision. Each published `images[].artifact` still identifies the
  **original build** in `artifacts`, with its original tag and revision
  label. Reused manifests still undergo the fresh scan, collision check
  and digest readback. A matching existing tag avoids the copy.
- Registry, the proof variants and the Alpha.3 selection are outside
  reuse. Consumers must read the per-role immutable references and
  both revisions; a consumer that only supports schema 1 should keep
  using the non-incremental selection. Matching Backend inputs do not
  establish compatibility with a separately built Workspace digest.

This slice deduplicates publication, not the current CI build. The
workspace context deliberately invalidates reuse on changes in another
included service because `COPY . .` is shared. To skip a producer build
later, first review a demonstrably complete per-role context and a
same-attempt Compose transfer that tests the selected OCI while retaining
its original build record. Durable evidence beyond Actions retention
and a move to one approval also need separate reviewed decisions.

### Proof vs. standard runtime

The [owner capability matrix](../alpha3-owner-execution.md) documents
the gap: the Automation lane exercises receiving on the proof Inventory
image and production/dispatch on the proof Inventory, Manufacturing and
Sales images. The standard published roles do not carry those feature
combinations. Keep the two evidence tracks distinct. For the smallest
follow-up, first qualify scoped reads and a non-binding Sales draft on
the exact standard digests (including OIDC, denials, replay and restart). If
installed receiving is required, review the Inventory activation and
runtime profile with its owner first; qualification of full production
and dispatch additionally needs reviewed Manufacturing and Sales images.
Run the selected scenario against those same immutable images before
claiming the corresponding installed capability.

## Follow-up evaluation (#475)

Keep the existing Backend and [Workspace](https://github.com/erp4us-org/erp4us-ui/issues/81)
publishers independent. The Backend selection can be dispatched as soon as its
own canonical artifacts qualify. Workspace owns its runtime and compatibility
evidence; its [current workflow](https://github.com/erp4us-org/erp4us-ui/blob/ac18ad52510d6c211b5920a1cd6a2a12dae40fed/.github/workflows/promote-workspace-runtime.yml)
still selects a reviewed Backend source and uses its protected publisher. A UI
follow-up can remove promotion pin churn locally while retaining evidence of
which Backend it was tested against. Changing Backend alone need not trigger a
new Workspace build if the same Workspace digest passes compatibility for the
new pair.

An automatic development publication path would have to reuse the existing
owner publisher and admit only a successful canonical `main` push from the
approved producer workflow and exact attempt; event delivery alone conveys no
authority. It would also need an approved replacement for the existing manual
handoff approval, with the same digest, evidence, allowlist, collision, and
readback checks. The measured publication step is short relative to pin CI, so
this change keeps manual approval and the fresh publication scan. Neither a PR
completion, a branch artifact nor a mutable latest tag is a candidate selector.

[Platform #68](https://github.com/erp4us-org/erp4us-platform/issues/68) and
[#81](https://github.com/erp4us-org/erp4us-platform/issues/81) own assembly:
select compatible Backend and Workspace digests explicitly from the separate
receipts, plus the required profile dependencies and migration inputs. Use
matching evidence where it applies and verify changed combinations with the
existing targeted joint pull-only checks, including OIDC and the affected
workflow. Do not select by publication order or assume matching source pins
prove exact-image compatibility. [Platform #167](https://github.com/erp4us-org/erp4us-platform/issues/167)
keeps its frozen Alpha.3 selection. Official release approval remains under
[#144](https://github.com/erp4us-org/erp4us/issues/144); deployment is separate.
