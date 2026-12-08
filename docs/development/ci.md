# CI checks and build caches

The [CI workflow](../../.github/workflows/ci.yml) validates changes; it does not publish releases or deploy. See the [quality matrix](../engineering/quality-gates.md) for equivalent local commands and the aggregate status. On pull requests, the `impact` job classifies the tested Git merge tree. Workflow/Compose syntax, contract/requirements and agent guidance validation always run. UI changes also run Compose, including strict checks, Playwright and npm audit. Markdown under `docs/` and known root editorial files do not need the runtime suite. Shared changes (including a common crate, Rust lockfile, contracts or workflow) trigger the full suite. Rename detection is disabled so both added and removed paths are classified. Keep the existing required check names; do not add a workflow-level path filter to `CI`.

Open a draft before costly local integration and use the hosted checks selected for that PR. Main pushes, merge groups, manual dispatches, and weekly monitoring always run the full system suite, including restart, backup/restore, JetStream, UI, and supply-chain checks. PR branches do not have a second `push` pipeline. Concurrency cancels superseded runs for the same event and ref; a main push still validates the integrated tree. Infrastructure image advisories retain their separate digest-change and weekly checks. The [backend runtime candidate runbook](backend-runtime-candidates.md) describes the main-only OCI archive handoff. Candidate publication, product release and exposure are separate decisions under the [stage policy](../engineering/release-stages.md).

When Compose checks are selected, `compose-images` builds seven backend images once in parallel on Linux amd64: Master Data, Article Delivery, Inventory, Procurement, Manufacturing, Sales and Diagnostics. Both `compose` and `compose-oidc` download the compressed images from the same workflow run and verify the source commit, archive checksum, platform, revision label, runtime configuration and layer identities before using them. The transfer artifacts expire after two days. The `compose` job runs the [synthetic bootstrap and recovery demo](recovery-demo.md) and scans the exact Manufacturing, Diagnostics, Sales, Inventory and Procurement images it uses.

`compose-oidc` builds a separate synthetic Inventory receiving proof image. If the publisher's identity build inputs still match the qualified pin, the job verifies the published Keycloak candidate's provenance and pulls its exact amd64 digest with read-only access. Changed inputs use the [independent development source recipe](identity.md#reference-image-qualification), which has separate provenance and retains the Maven transport fallback. The job exercises real preview sign-in and receiving in the browser and scans the exact identity image it ran. The independent [Preview identity advisory workflow](../../.github/workflows/preview-identity-image.yml) builds and scans the development recipe used by the local launcher; infrastructure image advisories also remain separate.

The shared runtime image action covers all seven images in the amd64 `compose-images` matrix and, when Rust checks are selected, Master Data, Article Delivery, Inventory and Procurement in the native arm64 `service-images` matrix. It checks architecture, source revision, entrypoint, non-root user and executable permissions and rejects fixable high and critical findings in the final runtime. The arm64 checks do not include a live arm64 Compose drill. `quality-gate` requires the selected matrices and both selected Compose jobs to succeed. See the [first successful main run with the parallel matrix](https://github.com/erp4us-org/erp4us/actions/runs/47161844160) and the [main baseline, attempt 2](https://github.com/erp4us-org/erp4us/actions/runs/47344582122/attempts/2) at `8d772c3773f2af8b51f9cfa739e4ddfe67d553f9`.

The separate [`registry-image` job](registry-runtime-candidate.md) runs on amd64 when Rust checks are selected. It uses the same image action and scans and exercises the exact image in an isolated synthetic workspace smoke. It does not change the business image matrices or bundle.

For each passing build that uses the shared action, `image-evidence-<service>-linux-<arch>` contains the OCI platform manifest digest, source commit, SPDX SBOM and BuildKit SLSA provenance statement. Both statements must describe that exact manifest. PR runs test the merge tree; their `source-commit.txt` identifies that tree. Evidence artifacts expire after seven days. The SPDX inventory describes the final image and can miss dependencies statically linked into executables; the Cargo advisory and license checks remain independent. These BuildKit attestations are unsigned CI evidence. The CI workflow does not push backend images to GHCR, and PR artifacts are never promoted to registry candidates.

### Main-only GHCR candidates

The builder and Preview identity publishers run on `main` after pushes affecting their respective sources or workflow, or on manual dispatch on `main`. Their PR jobs verify builds and scans with read-only permissions. Each publisher builds and scans the exact Linux amd64 image before pushing a `source-<commit>` tag, records the resulting digest, and attaches GitHub Actions provenance to that digest.

| Candidate | Verification before publishing | Successful main publication |
| --- | --- | --- |
| [`ghcr.io/erp4us-org/erp4us-builder-java`](../../.github/workflows/java-builder.yml) | Smoke-tests the exact Java/Maven toolchain and scans the builder. | [Run 47127995878](https://github.com/erp4us-org/erp4us/actions/runs/47127995878) at `003d1d1d865b5f655993987dcbd449b3d074a3c3` |
| [`ghcr.io/erp4us-org/preview-keycloak`](../../.github/workflows/publish-preview-identity.yml) | Verifies the pinned builder digest and its approved producer provenance before building and scanning the identity runtime. | [Run 47141478750](https://github.com/erp4us-org/erp4us/actions/runs/47141478750) at `014ce2eae7cfba52aae415027e45597f6591be14` |

These are build-tool and Preview identity candidates. Publication does not release the platform, deploy an environment, or satisfy the MVP acceptance checks. Release publication, release tags and deployment require separate maintainer approval; see [#1](https://github.com/erp4us-org/erp4us/issues/1).

The [backend development promotion](promotion-301/README.md) is a separate
manual-only workflow on canonical `main`. It re-verifies and re-scans the
reviewed archive inputs before copying existing OCI bytes to GHCR, and records
digest-based registry readback. Its default dispatch is read-only.

### Actions approval and default-branch rules

For [#18](https://github.com/erp4us-org/erp4us/issues/18), the active `main` rules reported by `gh api repos/erp4us-org/erp4us/rules/branches/main` require the GitHub Actions contexts `audit`, `contracts`, `rust` and `compose`, with the PR branch up to date. The [baseline main run](https://github.com/erp4us-org/erp4us/actions/runs/46744935395) passed these four checks and `quality-gate`. Inspect `gh pr checks <PR>` and `gh run list --workflow CI --branch main` to distinguish a waiting or failed PR run from the latest default-branch evidence.

The integration cannot inspect repository Actions approval settings (HTTP 403). A maintainer should verify that Copilot/untrusted PRs still need manual workflow approval, approve reviewed runs that are waiting, and verify that the required contexts stay bound to GitHub Actions. If organization policy prevents the necessary approval setting, the maintainer must configure it at the governing level. Keep the four existing contexts. Add `quality-gate` as a required context only after the [adoption evidence](../engineering/quality-gates.md#ci-adoption-and-review-only-checks) is available.

On pushes to `main` and manual CI runs on `main`, `erpctl-candidate` runs only after `quality-gate` succeeds. It builds from that run's exact commit, rehearses signature verification with disposable keys, tests the packaged executable and uploads a short-lived Linux amd64 artifact with a checksum and source commit. PRs and other branches cannot produce this gated candidate. The existing `erpctl-linux-amd64-ci-only` artifact from manual branch runs is for debugging and can exist even if another job fails. Neither artifact is a signed platform release.

| Cache | Contents and invalidation | Policy |
| --- | --- | --- |
| Rust | Swatinem workspace dependency artifacts and Cargo downloads keyed by runner/toolchain, manifests, lockfile and relevant build settings. CI disables incremental builds and debug info to keep dependencies compact. No workspace binaries or Cargo-installed tools. | Restore on checked refs; save on `main` only. |
| Docker | BuildKit `gha`, one scope per image and namespace. `cargo-chef` freezes the dependency recipe ahead of source compilation. Runtime stages use a pinned base and copy the release executables, not the build tools. | Save intermediate layers on `main`; other refs only import. A cache miss still builds the image normally. |
| npm | `~/.npm/_cacache`, keyed by Node pin, OS/architecture and `ui/package-lock.json`. `npm ci` still verifies the lockfile and installs fresh. | Restore on checked refs; save on `main` only. |

All caches are disposable and may be evicted. No credentials, `.env`, private registry configuration, or deployment artifacts belong in a cache. Keep the manual approval policy for Copilot PR workflows; do not use `pull_request_target` to run PR code. For a new compatible Rust service, include its build inputs in `.dockerignore`, give its image a separate scope, and keep module dependencies in the workspace. Monitor cache quota before adding scopes; if import/export outweighs recompilation, reduce retained layers or remove the least useful cache rather than bypassing checks.

Master Data and Article Delivery temporarily install the Bookworm PAM security update during the runtime build because the published base does not yet include the fix for CVE-2025-6020. Once an official pinned base contains the fix, remove the package upgrade layer and run the same release-image advisory gate.

## Baseline and measurement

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
