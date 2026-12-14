# CI checks and build caches

The [CI workflow](../../.github/workflows/ci.yml) runs the Alpha development gate on every pull request, merge group and main push. The required `audit`, `contracts`, `rust` and `compose` contexts always report. The workflow retains Rust format, Clippy, locked tests and binary builds, contract/guidance validation, workflow and Compose validation, and dependency checks. On PRs, `impact` verifies the compatibility UI formatter ratchet against the tested merge base. A same-repository change to `tests/integration/article_baseline.py` also selects the two core images and the core Compose benchmark/recovery lane. The diff disables rename detection to include removed paths. Keep job-level selection and do not add a workflow-level path filter to `CI`.

The `rust` job keeps live owner checks in the fast path. For example, Article PIM checks that a record is hidden across companies and tenants; the Registry observer and Procurement checks include denied reads; Inventory, Sales and Manufacturing check repeat effects at owner stores or the broker. On MongoDB and an S3-compatible store, Documents rejects altered bytes, repeats finalize without creating another version, and checks grants and scope. Dispatch and receipt transport exercise scoped JetStream. The `compose` check verifies the `rust` job and the results of any selected Compose lanes; `quality-gate` additionally checks infrastructure, contracts, audits and the image and coverage lanes. A selected skip, failure, cancellation or missing result fails the aggregate, as does an unexpected result from a lane that should have skipped.

Open a draft before costly local integration. At **02:05 UTC daily**, and on `workflow_dispatch`, CI runs the full system suite: recovery, joined services, real OIDC/browser flows, per-image scans and coverage. The extended owner suites (shortage inbox, Inventory receipt recovery and Article attributes) and the release-mode CLI build/signing rehearsal also run on these events; signed installer/recovery rehearsal remains dispatch-only. To rehearse the full CI workflow without publishing on a reviewed branch, use `gh workflow run ci.yml --ref <reviewed-branch> -f cache_namespace=v1 -f article_baseline=false`. Candidate packaging requires canonical `main`; branch dispatch can still upload the CI-only CLI executable for debugging.

Synthetic Alpha development gets fast feedback on authorization, scope and state integrity, with broader runtime regressions checked nightly or on demand. A green fast gate does not qualify an exact image set, clean install, public exposure, upgrade, backup or production recovery. Reuse matching immutable evidence where it applies and follow the separate [stage and release controls](../engineering/release-stages.md) before distribution or deployment.

On full runs, `compose-images` produces the seven default backend images once in parallel on Linux amd64: Master Data, Article Delivery, Inventory, Procurement, Manufacturing, Sales and Diagnostics. Three additional entries build the feature-enabled Inventory, Manufacturing and Sales images used only by the NovaMotion Automation proof. The lanes verify the image transfers from the same run and attempt before loading them. Diagnostics uses the original OCI archive and platform manifest, and [can skip its build on canonical main](backend-runtime-candidates.md#standard-diagnostics-reuse-499). The other transfers verify the revision, runtime configuration and layer identities. The transfers expire after two days.

| Lane | State and assertions |
| --- | --- |
| `compose-core` | The [synthetic bootstrap and recovery demo](recovery-demo.md), including restart, outbox, units, session names and restore, then Article delivery, broker and configuration checks. Also owns the optional Article measurement and dispatch-only installer rehearsal. |
| `compose-business` | Starts a fresh Article delivery/JetStream stack. The Manufacturing and Master Data seeds and Inventory stock seed feed one joined live Sales → Inventory → Procurement flow, with diagnostics before downstream consumer registration. Synthetic browser tests run against the live stack; the UI repository owns standalone Angular checks. Runtime scans still inspect the exact images used by these Compose services; Docker transfers verify config and layers but may change the OCI manifest/index identity. |
| `compose-novamotion` | Seeds and replays v1 cost evidence in a fresh project. The v2 Automation proof uses the retained v1 order, material plan and stock to verify isolation and replay. After the joined Automation execution, dispatch and scoped Demo, the lane removes and checks the volumes before testing empty v2 catalogs, reseed and scale. |
| `compose-oidc` | Receipt timing and the existing real-Keycloak browser flow, including scope/role denials. Separate projects isolate synthetic timing from Preview browser state. |

Each lane gets its own GitHub-hosted Docker daemon, loopback ports, named Compose project and newly generated synthetic credentials. Only the image artifacts cross runners. The protected `compose` context joins the four lane results and their attempt outputs. `quality-gate` verifies the join and checks the selected matrices and lanes. Use **Re-run all jobs** when retrying a Compose run; a partial retry cannot use prior-attempt artifacts or lane results.

`compose-oidc` builds a separate synthetic Inventory receiving proof image. If the publisher's identity build inputs still match the qualified pin, the job verifies the published Keycloak candidate's provenance and pulls its exact amd64 digest with read-only access. Changed inputs use the [independent development source recipe](identity.md#reference-image-qualification), which has separate provenance and retains the Maven transport fallback. The job exercises real preview sign-in and receiving in the browser and scans the exact identity image it ran. The independent [Preview identity advisory workflow](../../.github/workflows/preview-identity-image.yml) builds and scans the development recipe used by the local launcher; infrastructure image advisories also remain separate.

The shared runtime image action covers all seven default amd64 images and Master Data, Article Delivery, Inventory and Procurement in the native arm64 `service-images` matrix on full runs. It checks architecture, source revision, entrypoint, non-root user and executable permissions and rejects fixable high and critical findings in the final runtime. The arm64 checks do not include a live arm64 Compose drill.

The separate [`registry-image` job](registry-runtime-candidate.md) runs on amd64 on full runs. It uses the same image action and scans and exercises the exact image in an isolated synthetic workspace smoke. It does not change the business image matrices or bundle.

For each passing image that uses the shared action, `image-evidence-<service>-linux-<arch>` (with `-<attempt>` for the default Compose images) contains the OCI platform manifest digest, original build commit, SPDX SBOM and BuildKit SLSA provenance statement. Both statements must describe that exact manifest. PR runs build and test the merge tree; their `source-commit.txt` identifies that tree. Evidence artifacts expire after seven days. The SPDX inventory describes the final image and can miss dependencies statically linked into executables; the Cargo advisory and license checks remain independent. These BuildKit attestations are unsigned CI evidence. The CI workflow does not push backend images to GHCR, and PR artifacts are never promoted to registry candidates.

### Main-only GHCR candidates

Infrastructure image advisories (02:11 UTC), the Java builder (02:23 UTC), the loopback Preview identity source image (02:31 UTC) and the registry-builder Preview identity recipe (02:39 UTC) run nightly and on relevant PR paths with read-only permissions. For infrastructure advisories, Compose changes scan only changed image pins; scanner installer changes scan all three. Workflow-only changes get static validation in `infra`; use manual dispatch for a live rehearsal of changes to the scan workflow. Nightly and manual runs scan all three pins, and existing advisory failures still apply to unchanged pins. Migration and PLM fixtures remain path-scoped.

The Java builder and Preview identity publishers require `publish=true` on a manual dispatch from canonical `main`; verification is the default. Each publisher builds and scans the exact Linux amd64 image before pushing a `source-<commit>` tag, records the resulting digest, and attaches GitHub Actions provenance to that digest. The Preview publisher uses the existing digest-pinned Java builder and verifies its original attestation. The full CI OIDC lane can still verify and rescan the previously published identity digest when the build inputs match; changing the build inputs uses the independent source build.

| Candidate | Verification before publishing | Successful main publication |
| --- | --- | --- |
| [`ghcr.io/erp4us-org/erp4us-builder-java`](../../.github/workflows/java-builder.yml) | Smoke-tests the exact Java/Maven toolchain and scans the builder. | [Run 47127995878](https://github.com/erp4us-org/erp4us/actions/runs/47127995878) at `003d1d1d865b5f655993987dcbd449b3d074a3c3` |
| [`ghcr.io/erp4us-org/preview-keycloak`](../../.github/workflows/publish-preview-identity.yml) | Verifies the pinned builder digest and its approved producer provenance before building and scanning the identity runtime. | [Run 47141478750](https://github.com/erp4us-org/erp4us/actions/runs/47141478750) at `014ce2eae7cfba52aae415027e45597f6591be14` |

These are build-tool and Preview identity candidates. Publication does not release the platform, deploy an environment, or satisfy the MVP acceptance checks. Release publication, release tags and deployment require separate maintainer approval; see [#1](https://github.com/erp4us-org/erp4us/issues/1).

The [backend development promotion](promotion-301/README.md) is a separate
manual-only workflow on canonical `main`. The dispatch supplies the exact
reviewed archive identities. It re-verifies and re-scans those inputs before
copying existing OCI bytes to GHCR, and records digest-based registry readback.
Its default dispatch is read-only.

### Actions approval and default-branch rules

For [#18](https://github.com/erp4us-org/erp4us/issues/18), the active `main` rules reported by `gh api repos/erp4us-org/erp4us/rules/branches/main` require the GitHub Actions contexts `audit`, `contracts`, `rust` and `compose`, with the PR branch up to date. The [baseline main run](https://github.com/erp4us-org/erp4us/actions/runs/46744935395) passed these four checks and `quality-gate`. Inspect `gh pr checks <PR>` and `gh run list --workflow CI --branch main` to distinguish a waiting or failed PR run from the latest default-branch evidence.

The integration cannot inspect repository Actions approval settings (HTTP 403). A maintainer should verify that Copilot/untrusted PRs still need manual workflow approval, approve reviewed runs that are waiting, and verify that the required contexts stay bound to GitHub Actions. If organization policy prevents the necessary approval setting, the maintainer must configure it at the governing level. Keep the four existing contexts. Add `quality-gate` as a required context only after the [adoption evidence](../engineering/quality-gates.md#ci-adoption-and-review-only-checks) is available.

On nightly or manual CI runs on canonical `main`, `erpctl-candidate` runs only after the current attempt's `quality-gate` succeeds. It builds from that run's exact commit, rehearses signature verification with disposable keys, tests the packaged executable and uploads a short-lived Linux amd64 artifact with a checksum and source commit. Neither this artifact nor the CI-only CLI executable is a signed platform release.

| Cache | Contents and invalidation | Policy |
| --- | --- | --- |
| Rust | Swatinem workspace dependency artifacts and Cargo downloads keyed by runner/toolchain, manifests, lockfile and relevant build settings. CI disables incremental builds and debug info to keep dependencies compact. No workspace binaries or Cargo-installed tools. | Restore on checked refs; save on `main` only. |
| Docker | BuildKit `gha`, one scope per image and namespace. `cargo-chef` freezes the dependency recipe ahead of source compilation. Runtime stages use a pinned base and copy the release executables, not the build tools. | Save intermediate layers on `main`; other refs only import. A cache miss still builds the image normally. |
| npm | `~/.npm/_cacache`, keyed by Node pin, OS/architecture and `ui/package-lock.json`. `npm ci` still verifies the lockfile and installs fresh. | Restore on checked refs; save on `main` only. |

All caches are disposable and may be evicted. No credentials, `.env`, private registry configuration, or deployment artifacts belong in a cache. Keep the manual approval policy for Copilot PR workflows; do not use `pull_request_target` to run PR code. For a new compatible Rust service, include its build inputs in `.dockerignore`, give its image a separate scope, and keep module dependencies in the workspace. Monitor cache quota before adding scopes; if import/export outweighs recompilation, reduce retained layers or remove the least useful cache rather than bypassing checks.

Master Data and Article Delivery temporarily install the Bookworm PAM security update during the runtime build because the published base does not yet include the fix for CVE-2025-6020. Once an official pinned base contains the fix, remove the package upgrade layer and run the same release-image advisory gate.

## Baseline and measurement

### Compose lanes (#473)

The successful pre-split attempts below ran the same Compose assertions. Times come from the Actions jobs API. Gate elapsed is from workflow start through `quality-gate` completion; runner time is the sum of job wall times through that gate, excluding main-only packaging and skipped jobs. Queue is job creation to start, after dependency waits; the first runner started three seconds after workflow start in both attempts.

| Metric | [Main 48636991501](https://github.com/erp4us-org/erp4us/actions/runs/48636991501/attempts/1) | [PR 48628864644](https://github.com/erp4us-org/erp4us/actions/runs/48628864644/attempts/1) |
| --- | ---: | ---: |
| Gate elapsed | 28:02 | 29:33 |
| Runner time through gate | 70:24 | 68:54 |
| Slowest default image matrix row | 2:37 (Inventory) | 2:43 (Sales) |
| Serialized `compose` job | 25:05 | 26:26 |
| `compose-oidc` job | 5:57 | 6:50 |
| Per-job queue range | 1–5 s | 2–4 s |
| Recovery bootstrap / Article delivery / config | 43 / 89 / 43 s | 31 / 85 / 41 s |
| Material plan through issuance / synthetic browser | 215 / 65 s | 208 / 79 s |
| NovaMotion v1 / v2 including Automation, reset and scale | 32 / 440 s | 27 / 415 s |
| Serial Automation image builds (Inventory / Manufacturing / Sales) | 93 / 133 / 56 s | 99 / 188 / 135 s |

Each normal image transfer used about 41–47 MB (312 MB total per consumer). Save plus upload took 2–5 seconds per row; download plus verified load took 9–11 seconds per consumer. The existing npm restore steps took 1–4 seconds. The main Automation build logs show BuildKit cache imports and cached compilation vertices, yet the three build steps still consumed 282 seconds together. The split adds three proof transfers and extra runner setup while allowing the live lanes to overlap.

In the [first split PR attempt](https://github.com/erp4us-org/erp4us/actions/runs/48652725289/attempts/1), all ten matrix rows succeeded. The three proof rows took 1:49, 3:05 and 1:40 respectively (including setup and transfer); their compressed artifacts totaled 137 MB. The four live lanes each queued for two seconds after the matrix. The 3:05 Manufacturing proof row became the matrix prerequisite, compared with the slowest pre-split PR row at 2:43. This is a partial observation; elapsed and runner-time comparisons require a completed successful attempt.

#### Completed split comparison (#475)

[#474](https://github.com/erp4us-org/erp4us/pull/474) merged at `77d581e7cee0ebfc7de93e5ac12cd3705dc2264c`. All selected jobs passed in the compared attempts. Durations are minutes:seconds except where noted. Total elapsed and runner time also include main-only packaging; elapsed ends at the last successful job's completion. Runner time sums job wall times without billing rounding.

| Metric | Baseline PR | [Split PR 48655743634](https://github.com/erp4us-org/erp4us/actions/runs/48655743634/attempts/1) | Baseline main | [Split main 48662258723](https://github.com/erp4us-org/erp4us/actions/runs/48662258723/attempts/1) |
| --- | ---: | ---: | ---: | ---: |
| Gate elapsed | 29:33 | 13:29 | 28:02 | 12:18 |
| Runner time through gate | 68:54 | 54:49 | 70:24 | 55:28 |
| Total elapsed | 29:33 | 13:29 | 28:43 | 12:56 |
| Total runner time | 68:54 | 54:49 | 71:29 | 56:16 |
| Slowest default image matrix row | 2:43 | 1:13 | 2:37 | 1:17 |
| Slowest split proof matrix row | — | 2:49 | — | 2:37 |
| Serialized Compose / split business lane | 26:26 | 9:25 | 25:05 | 9:04 |
| Core / NovaMotion lanes | — | 3:27 / 8:43 | — | 3:50 / 8:33 |
| OIDC lane | 6:50 | 4:27 | 5:57 | 4:31 |
| Per-job queue range | 2–4 s | 2–5 s | 1–5 s | 1–4 s |

Gate elapsed fell by 16:04 on the PR and 15:44 on main; gate runner time fell by 14:05 and 14:56 respectively. The business lane finished last in both split attempts. The longest matrix prerequisite was the Manufacturing proof row. Uploads took 1–3 s per row except the main Inventory proof at 12 s. The composite setup step (including download and verified load) took 17–26 s per PR lane and 23–47 s on main; the jobs API reports it as one step, so those numbers are not transfer-only times. NovaMotion v2 took 449 s on the split PR and 415 s on split main; purchase planning and issuance took 205 s and 204 s. Cache and runner conditions also varied, so the differences are observed savings, not isolated causal estimates.

Collect job and step timestamps with `gh api --paginate "repos/erp4us-org/erp4us/actions/runs/<run>/attempts/<attempt>/jobs?per_page=100"`. Keep PR read-only cache runs and main cache-export runs separate. Report p50/p95 only after collecting enough comparable successful samples.

### Development promotion baseline (#475)

In the Alpha.3 Backend sample, the selected [producer](https://github.com/erp4us-org/erp4us/actions/runs/48636991501/attempts/1) started at 20:11:24 UTC; both candidate ZIPs existed by 20:39:53. The [#472 pin PR CI](https://github.com/erp4us-org/erp4us/actions/runs/48643219891/attempts/1) took 25:01 elapsed and 51:06 runner time. Its [main CI](https://github.com/erp4us-org/erp4us/actions/runs/48648149990/attempts/1) took 28:07 elapsed and 55:04 runner time, overlapping approval and publication. Both repeated the seven default image build jobs and the three serial Automation proof builds; cache reuse may have avoided recompilation. Neither supplied the promoted ZIPs.

The [read-only dispatch](https://github.com/erp4us-org/erp4us/actions/runs/48648256974/attempts/1) took 0:41 elapsed / 0:37 runner time. The [publish dispatch](https://github.com/erp4us-org/erp4us/actions/runs/48648688387/attempts/1) took 2:14 elapsed / 2:09 runner time to successful completion at 21:14:37. That is **34:44 from the later qualified ZIP**, or **1:03:13 from producer start**, to the completed Backend receipt. Promotion re-scanned and copied existing images; it built none. These times do not include Workspace publication, Platform assembly or joint verification.

Dispatch-time selection removes both pin-only CI runs from future candidate selection, without shortening required source CI or changing the scan and approval procedure. The 106:10 runner minutes for the historic pin PR and main runs illustrate the work avoided; the main run was concurrent and is not additive elapsed time. The first authorized use should record ZIP readiness, dispatches, approval waits and receipt times. To measure a complete development candidate, also record the later of Backend and Workspace qualification, the selected set, and Platform joint-verification completion. The 15–30 minute target from already qualified images is aspirational; there is no measured post-change publication or complete candidate yet.

### Incremental publication (#496)

Two successful canonical producer samples differed only in `ROADMAP.md`:
[48691183079](https://github.com/erp4us-org/erp4us/actions/runs/48691183079/attempts/1)
and [48698376397](https://github.com/erp4us-org/erp4us/actions/runs/48698376397/attempts/1).
Elapsed from merge ([#481](https://github.com/erp4us-org/erp4us/pull/481),
[#484](https://github.com/erp4us-org/erp4us/pull/484)) to the Backend ZIP was
12:37 and 13:06, respectively (3 s and 2 s from merge to run creation).
The standard Sales build/scan jobs took 1:26 and 1:10; the final packaging
jobs queued for two and one seconds and ran for 0:11 and 0:13.
These are producer samples; neither includes dispatch, approval wait,
promotion, or a Workspace/Platform install.

Local read-only selection of these explicit attempts took **7.9 s** for
metadata. Fetching and verifying the original
[previous ZIP](https://github.com/erp4us-org/erp4us/actions/runs/48691183079/artifacts/16477327324)
and [selected ZIP](https://github.com/erp4us-org/erp4us/actions/runs/48698376397/artifacts/16480786320)
took **5:19** over the sandbox connection (708 MB combined). With both ZIPs
already local, verification took **9.0 s**. All seven roles selected the
older digest, preserving the original build and newer selection identities.
Trivy 0.76.2 passed all seven older OCI layouts in **2.4 s** with a warm local
cache. These numbers measure preflight and scan on one pair; they do not
establish hosted transfer or publication savings. The current-only
schema 1 handoff over the same selected ZIP was byte-identical to the
pre-change publisher's handoff.

The [incremental selector](promotion-301/README.md#incremental-selection-496)
eliminates manual copying of Actions IDs and digest fields. Rehearsals can
queue independently of the serialized publisher. The existing dry-run
review, fresh scan and approved publication dispatch remain in place.
On reuse the selector pays for the earlier archive download and can avoid
registry copies when the original tags already match. Queue and publish
savings cannot be measured without an authorized dispatch. The first
authorized measurement should capture merge, CI start, ZIP readiness,
selector, both dispatch queues, dry-run finish, approval, final readback,
Workspace readiness, and exact-set pull-only verification. The 10–20 min
individual-service and 30–45 min coherent-candidate targets are not
verified.

### Diagnostics producer reuse measurement (#501)

The [first canonical main attempt with reuse enabled](https://github.com/erp4us-org/erp4us/actions/runs/48792350022/attempts/1)
at `fe7294ca0e10d8ff3cad6cddef9c3a807fce8f18` found no matching input and
built Diagnostics. The [row log](https://github.com/erp4us-org/erp4us/actions/runs/48792350022/job/150008627145)
shows both Cargo compilation vertices hit BuildKit cache. Its new
[staging ZIP](https://github.com/erp4us-org/erp4us/actions/runs/48792350022/artifacts/16526481385)
is 47,429,933 bytes, digest
`sha256:35c04eac2b065dc8c4a9a6d8155a3c21a2e6cf1f3b32ffe259ab0a6f6f55d778`,
and expires at 2026-12-13 13:29:38 UTC. The archive's recorded Linux amd64
manifest is `sha256:0036926a46e4550f0d2dd9e9bdb01bda5a43cf7bf988cff1414f8d05f6082e23`.
The staging artifact is eligible only after the whole producer attempt passes
and only for matching inputs.

The samples below use ten matrix rows, the same Compose lane structure and
the default cache namespace on canonical main. Matrix elapsed is from the
first row's start to the last row's completion; runner time sums row wall
times without billing rounding. Gate timing uses the same convention as
the split comparison above. Runner load and source revisions differ.

| Metric | [#474 fresh baseline](https://github.com/erp4us-org/erp4us/actions/runs/48662258723/attempts/1) | [Recent fresh](https://github.com/erp4us-org/erp4us/actions/runs/48758573973/attempts/1) | [Pre-pilot fresh](https://github.com/erp4us-org/erp4us/actions/runs/48782305855/attempts/1) | [Pilot seed, fresh](https://github.com/erp4us-org/erp4us/actions/runs/48792350022/attempts/1) |
|---|---:|---:|---:|---:|
| Matrix elapsed | 2:38 | 2:16 | 2:31 | 2:15 |
| Matrix runner time | 14:18 | 14:01 | 14:11 | 14:08 |
| Diagnostics row | 1:10 | 1:04 | 1:08 | 1:06 |
| Diagnostics build, native verification and scan composite | 0:23 | 0:22 | 0:23 | 0:21 |
| Gate elapsed | 12:18 | 12:21 | 12:38 | pending at measurement |
| Runner time through gate | 55:28 | 57:28 | 58:24 | pending at measurement |

Manufacturing Automation was the last matrix prerequisite in all four
samples; the business lane finished last in the three completed gate
samples. Diagnostics finished 1:09 before the final matrix row in the
pilot seed. Its selection miss took under a second in the log; the warm
BuildKit action took about 10 seconds, with a further 9 seconds for Buildx
setup and 7 for Buildx cleanup. Locally, a read-only ZIP fetch took 32.1
seconds; hash, extraction and role receipt verification took another 0.4
seconds with the ZIP on disk, excluding Docker load, scan and job metadata
lookup. This sandbox transfer already exceeded the avoided hosted BuildKit
and Buildx steps in that sample. The network paths differ, so it does not
establish a hosted runner-time regression or saving. Keep the one-role pilot
and compare hosted hit overhead before expanding archive retrieval.

The context reduction removes 12 tracked files (43,052 bytes) from the
shared SDK compatibility snapshots. The [first #502 Diagnostics PR row](https://github.com/erp4us-org/erp4us/actions/runs/48792966052/job/150010699570)
built and scanned successfully and reported 2.71 MB of context vs 2.75 MB
in the pilot seed. Both `COPY . .` vertices ran on that PR after the change.
This is context evidence; PR and main cache modes differ and the row timing
is not a savings estimate.

No naturally occurring unchanged qualified main run was available at
measurement; zero skipped BuildKit builds were observed. The existing
read-only [CI dispatch](https://github.com/erp4us-org/erp4us/actions/workflows/ci.yml)
is `main`, `cache_namespace=v1`, `article_baseline=false`
(`gh workflow run ci.yml --ref main -f cache_namespace=v1 -f article_baseline=false`).
Use it only while a matching successful attempt's fresh staging artifact is
unexpired. After a context change, first let a canonical run seed the new
context; the prior ZIP cannot prove it. `benchmark-v1` disables selection
and uses a different cache namespace, so a cold benchmark is not a matched
warm fallback. This rehearsal was not dispatched for #501.

On a hit, record selector duration (including download, validation and
load), the skipped BuildKit step, fresh scan and `-reused` staging receipt,
and verify the selected manifest was loaded in all Compose lanes. Compare
matrix elapsed, summed runner time and gate critical path with a fresh
default-namespace run under comparable conditions. If hosted retrieval plus
validation is slower than the warm build's avoided work, prefer the warm
build for this role rather than adding selectors. Receipt and exact-image
checks apply in either case.

### Historical baseline

Times below exclude the wait before Actions starts. These are complete successful runs on GitHub-hosted runners before this change.

| Run | Total | `compose` | `rust` | `audit` | `contracts` |
| --- | ---: | ---: | ---: | ---: | ---: |
| [Heartbeat on main](https://github.com/erp4us-org/erp4us/actions/runs/45699579033) | 9:02 | 8:58 | 1:25 | 2:18 | 0:22 |
| [Heartbeat PR](https://github.com/erp4us-org/erp4us/actions/runs/45696793782) | 9:09 | 9:02 | 1:33 | 2:27 | 0:21 |
| [Previous main](https://github.com/erp4us-org/erp4us/actions/runs/45694722381) | 8:00 | 7:58 | 1:36 | 3:05 | 0:12 |
| [Messaging PR](https://github.com/erp4us-org/erp4us/actions/runs/45689113509) | 10:01 | 9:54 | 1:51 | 2:36 | 0:12 |
| [Inventory PR](https://github.com/erp4us-org/erp4us/actions/runs/45559024276) | 7:07 | 7:03 | 2:10 | 2:32 | 0:20 |

The heartbeat run spent 249 seconds across the two Compose build/start steps, 165 seconds on delivery/config/broker checks, and 77 seconds on UI build and Playwright. `cargo install cargo-audit` alone took 134 seconds; CI now uses the same pinned auditor version's checksummed Linux binary and still fetches the advisory database. Historical logs show npm cache hits in all four sampled runs (about 76 MiB each). There was no persistent Rust or BuildKit cache; six npm entries used 470,480,052 bytes at inventory time. An older baseline with fewer tests is useful for locating cost, not for claiming savings.

Local BuildKit validation, repeating each build with identical inputs on the same builder: Master Data's cold dependency and final build vertices took 165.3 s and 12.5 s; Article Delivery's took 135.4 s and 19.7 s. Both vertices hit the warm cache for each image (4/4), and each complete warm rebuild took about 0.3 s. This measures local layer reuse, not remote cache transfer or end-to-end hosted speedup.

### Hosted cold/warm results

The [cold](https://github.com/erp4us-org/erp4us/actions/runs/45703792935/attempts/1) and [warm](https://github.com/erp4us-org/erp4us/actions/runs/45703792935/attempts/2) attempts ran the full suite successfully at the same reviewed SHA (`9a57f5b51925`). All used standard Ubuntu 24.04 runners. The Compose runner image changed from `20261116.376.1` to `20261122.23.1` between attempts; the baseline used the latter. The Rust runner image was `20261116.133.1` in both attempts. These are single-run observations, not an estimate of long-term hit rate.

| Metric | Matched baseline | Cold | Warm |
| --- | ---: | ---: | ---: |
| Total elapsed | 9:02 | 10:12 | 4:41 |
| `compose` | 8:58 | 10:07 | 4:36 |
| `rust` | 1:25 | 1:50 | 1:30 |
| `audit` | 2:18 | 0:21 | 0:25 |
| `contracts` | 0:22 | 0:21 | 0:18 |
| Sum of job durations | 13:03 | 12:39 | 6:49 |

The warm run saved **4:21 (48%)** in elapsed time versus baseline. The cold run took **1:10 longer**, with 121.5 seconds of BuildKit cache export on the critical path. Both Docker build steps combined fell from 353 seconds cold to 6 seconds warm, including the image load. The four warm cache hits skipped roughly 179 seconds of cold Docker compilation (the two `cook` and two final Cargo timings, excluding the separate cargo-chef installation). Cargo's reported Clippy and test build times fell from 65.35 to 53.84 seconds combined; the Rust job now also runs the broker test, previously part of Compose.

| Cache | Hits cold / warm | Observed stored size | Restore cold / warm | Save cold / warm |
| --- | --- | --- | --- | --- |
| Rust workspace | 0/1 / 1/1 exact | 196.4 MiB | 1 s miss / 5 s | 17 s / skipped |
| npm downloads | 0/1 / 1/1 exact | 76.0 MiB | <1 s miss / 1 s | 2 s / skipped |
| BuildKit | 0/4 / 4/4 compile vertices | 29.5 KiB benchmark indexes across both attempts; 1.61 GiB of shared BuildKit blobs on `main` | Manifest import 0.1 s + <0.1 s in both runs | 77.2 s + 44.3 s / 0.6 s + 0.6 s |

GitHub does not attribute shared blob bytes to individual BuildKit scopes in the cache listing. The manifest timer excludes lazy layer fetches; the warm image steps bound the combined restore/load cost. Ordinary PRs do not pay the trusted cache export cost. Track cold export cost and blob growth before adding more image scopes.

### Repeating the benchmark

Dispatch `CI` on the reviewed revision with a fresh benchmark namespace, then rerun the successful run at the same SHA. Rotate the benchmark namespace rather than deleting shared caches. Run sequentially, confirm the first run misses all three caches, and record the runner image versions from job setup.

For each run, record start-to-finish time, every job's duration, and sum of job durations. Inspect named job steps with `gh run view <id> --json jobs` and use `gh run view <id> --log` for cache and compile timings. Record exact and fallback Rust/npm restores separately; for each image count cached `cargo chef cook` and final `cargo build` vertices out of the two eligible vertices, not merely whether the cache index imported. Record the BuildKit import/export durations and the Rust/npm restore/save step durations. Use `gh cache list --ref refs/heads/main --limit 100 --json key,sizeInBytes` to inventory the namespace before and after, including BuildKit layer blobs if visible; mark any unobservable metric unavailable rather than zero. Compare matching compile vertices and Rust steps, not total wall time, to estimate compilation avoided. Report the cold run's export overhead separately from read-only PRs.

`sccache` is deferred: it would add another storage policy and cache transfer path before the existing Rust and Docker caches have been measured. `cargo-nextest` is also deferred: current evidence shows compilation and Compose dominate, and switching the runner would still require retaining doc tests, ignored broker tests, and existing semantics. Revisit both only if measurements show a remaining bottleneck they can reduce.
