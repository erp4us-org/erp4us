# Quality gates

**Purpose and scope.** Use native tools through one read-only source check interface. Files generated under ignored build/output directories are not source changes. A failing group exits nonzero with the native output and a next step; unknown options exit 2.

## Local checks

Use these groups for focused local verification according to the [development PR workflow](agent-workflow.md#development-prs). Open the draft before costly integration and use the existing hosted suites where they cover the change. The group table maps coverage; it does not require running every group locally.

Use Git, Python 3.12 (CI; 3.11+ for built-in TOML), Bash/POSIX shell tooling, the [pinned Rust toolchain](../../rust-toolchain.toml) with rustfmt and Clippy, and Node from [`ui/.nvmrc`](../../ui/.nvmrc) with npm. Install pinned Python packages in an isolated environment and UI packages from the lockfile:

```sh
python3 -m venv .venv
. .venv/bin/activate
python -m pip install -r tests/contracts/requirements.txt
(cd ui && npm ci)
```

For infrastructure use Docker Compose v2, actionlint 1.7.12 and ShellCheck 0.11.0 on `PATH`. On Linux x86_64, `sh scripts/quality/install-tool.sh <tool> <directory>` downloads the versioned, checksummed upstream binary to a directory you choose. For other platforms use a trusted package of the same version. No validator installs tools or starts services.

| Local group | Existing CI placement | What it checks |
| --- | --- | --- |
| `./scripts/quality/check.sh --guidance` | `contracts` | Agent Skills and engineering links (local paths), architecture/ratchet/aggregate fixtures. Does not verify agent behavior or link fragments. |
| `./scripts/quality/check.sh --contracts` | `contracts` | SDK NATS envelope provenance and byte equality, OpenAPI, JSON Schema, known semantic references and NATS fixtures, historic Article compatibility, and requirements/index/tests. |
| `./scripts/quality/check.sh --rust` | `rust` | Cargo metadata ownership, manifest lint inheritance, no direct `async-nats` in backend workspace members, workspace rustfmt/Clippy/locked tests. |
| `./scripts/quality/check.sh --ui` | Local compatibility UI check; standalone CI is owned by [erp4us-ui](https://github.com/erp4us-org/erp4us-ui) | Prettier with the temporary legacy ratchet, targeted TypeScript/Angular ESLint, strict Playwright typing and strict Angular build. |
| `./scripts/quality/check.sh --infra` | `infra` (required by `contracts`) | actionlint (including inline ShellCheck), standalone shell files and the Compose base plus delivery overlay model using inert fixture values. Does not start any service. |

Pass multiple named groups in order or use `--all` (also the default). Use `./scripts/quality/format.sh --rust` or `./scripts/quality/format.sh --ui src/example.ts` from any directory. For a formatted or deleted legacy UI file, remove its entry from `ui/format-baseline.json`. CI rejects added or rehashed entries after initial adoption. Keep formatting-only changes separate where that reduces review or merge conflicts.

When changing enforcement, also run `python3 tests/quality/prove_native.py`. It exercises both passing and intentionally invalid inputs with the installed Rust, UI, OpenAPI and workflow tools. It uses temporary files or standard input, never application sources.

The contract check fetches the exact public SDK commit pinned in `Cargo.toml` and `Cargo.lock`. For offline checks, set `SDK_GIT` to a local SDK Git repository containing that commit (for example, `SDK_GIT=/path/to/sdk ./scripts/quality/check.sh --contracts`). The check reads committed SDK files and fails if the commit is unavailable or the vendored envelope is missing or differs in raw bytes. Backend schema references resolve locally.

To roll back the adoption, restore the previous SDK revisions and matching `Cargo.lock`, envelope bytes and specification reference together in a reviewed backend PR. When rolling back to a revision before the bundle existed, revert the bundle gate with the adoption. Rerun the contract and locked owner checks and coordinate any later Platform pin rollback separately.

### Backend development image

Prefer the Linux amd64 Sortie backend image for local `--rust` checks. [Platform publication run 47545474634, attempt 1](https://github.com/erp4us-org/erp4us-platform/actions/runs/47545474634/attempts/1) qualified tag `source-46ec6438e3fb8923c23819daf91456eb89803b00-run-47545474634-1` on `main` at `46ec6438e3fb8923c23819daf91456eb89803b00`. Pull by the manifest subject digest below. For pin updates, verify the producer workflow and source revision as described in the [Platform runbook](https://github.com/erp4us-org/erp4us-platform/blob/46ec6438e3fb8923c23819daf91456eb89803b00/docs/development/sortie-images.md) and follow the existing dependency maintenance policy.

Run from the root of the assigned checkout as its non-root owner on a disposable runner. Use synthetic fixtures and a checkout free of local credentials or `.env` files. Pull on the host using anonymous access if available or approved runner-scoped package-read access. Keep GitHub operations on the host.

```sh
(
  set -eu
  image=ghcr.io/erp4us-org/erp4us-sortie-backend@sha256:56f9d522592d9a1b2792d3e3cd721bca9ace5080ea3cc47f84fb8e8137e134fe
  test "$(id -u)" -ne 0
  test -O "$PWD"
  git rev-parse HEAD
  docker pull --platform linux/amd64 "$image"
  docker run --rm --init --platform linux/amd64 \
    --user "$(id -u):$(id -g)" --workdir /workspace \
    --env HOME=/tmp/agent-home \
    --env CARGO_HOME=/tmp/agent-home/cargo \
    --env CARGO_TARGET_DIR=/tmp/agent-home/target \
    --env MAVEN_OPTS=-Duser.home=/tmp/agent-home \
    --mount "type=bind,src=$PWD,dst=/workspace" \
    "$image" /bin/bash -ec '
      id
      test "$(id -u)" -ne 0
      test ! -e /var/run/docker.sock
      mkdir -p "$CARGO_HOME"
      probe=$(mktemp /workspace/.backend-smoke.XXXXXX)
      trap "rm -f -- \"\$probe\"" EXIT
      printf "%s\n" synthetic-backend-smoke > "$probe"
      test "$(cat "$probe")" = synthetic-backend-smoke
      rustc -V
      cargo -V
      cargo fmt --version
      cargo clippy --version
      python3 --version
      java -version
      mvn -version
      cargo fetch --locked
      ./scripts/quality/check.sh --rust
    '
)
```

The image includes Rust 1.100.0 with rustfmt and Clippy, Python 3.13, Temurin 21.0.13.1+2 and Maven 3.9.16. Use the checkout's `rust-toolchain.toml` to check compatibility. Cargo uses public dependencies from `Cargo.lock`; Java and Maven need no dependency installation for this repository's Rust suite. The example uses a disposable home, download cache and build directory. If reusing a cache, keep only dependency downloads, scoped to the checkout or agent slot and trust context; invalidate on toolchain, architecture or lockfile changes. Keep build outputs, credentials and dependency configuration out of shared caches.

Use the [native setup above](#local-checks) on a disposable runner when Docker, GHCR access or a compatible verified image is unavailable. With the pinned toolchain installed, run `cargo fetch --locked` and `./scripts/quality/check.sh --rust`. Use the native Python environment for `--guidance` and `--contracts`; the backend image does not supply their Python packages. Run Docker-backed integration checks separately with the documented synthetic fixtures on a disposable runner with an isolated daemon. Do not mount a host home, credential store, another checkout or a shared Docker socket, and do not use privileged mode. Record the checkout revision, commands and results, including any fallback. Publication smoke evidence does not establish that the local checkout invocation passed.

## Mandatory runtime and supply-chain checks

The wrapper is a static and workspace-unit entry point, not a substitute for real dependency tests or advisories. CI MUST retain the existing real MongoDB replica-set fixtures, NATS integration, Compose restart/outbox/restore and scope tests, npm audit, Playwright and axe, Rust advisories and cargo-deny, service image scan and independent infrastructure image scans. The [CI runbook](../development/ci.md) describes which events and changes select these suites. The Manufacturing Preview's separate identity advisory gate and explicit proof feature combinations remain in effect. For local equivalents see the [application quickstart](../../README.md) and the CI runbook. Use an isolated Compose project and unused loopback ports for integration work.

On schedule and manual dispatch, CI additionally runs `cargo-llvm-cov` 0.9.2 with the toolchain's `llvm-tools-preview`:

```sh
rustup component add llvm-tools-preview
sh scripts/quality/owner-coverage.sh target/owner-coverage
```

See the [owner-path coverage runbook](../development/owner-coverage.md) for the affected-path policy, package reports, live suites and assertion guard. Compare affected files with the same instrumentation on the reviewed main revision. Explain reductions in critical exercised paths and replace lost evidence before merge.

## CI adoption and review-only checks

Keep existing required `audit`, `contracts`, `rust` and `compose` contexts. `contracts` already fails if infrastructure validation or PR impact analysis fails, so those checks do not depend on a rule change. The workflow's `quality-gate` requires success for always-on checks and every selected suite and accepts skips only when the event and impact result explicitly permit them. After observing a docs-only PR, UI-only PR, full PR and merge-group run, ask the maintainer to add `quality-gate` as a required status in the existing ruleset using the GitHub Actions integration. Do not remove existing checks or add a workflow-level path filter. No rule changes are made by this branch.

Review rules without a safe automated signal: authorization and database filters, migration and data ownership, frontend architecture and token use, design/accessibility, complexity and broad contract compatibility. Evaluate targeted, structured fitness checks when repeatable violations justify them. Do not add Kubernetes or Dockerfile linters, duplicate scanners, global percentage gates or a mandatory remote analyzer without an observed need. Preserve existing GitHub secret scanning and push protection; [review the baseline](baseline.md).

**Examples and counterexamples.** The isolated [validator fixtures](../../tests/quality/test_foundation.py) reject an unexpected skipped job or a dependency on another owner's package. Treating every skipped job as success, formatting source in a CI check, or relaxing an advisory policy to merge is prohibited.

**Exceptions and references.** Use the [exception process](README.md#rule-strength-and-exceptions) and preserve the [infrastructure standard](infrastructure.md). Last known performance and cache policy live in the [CI runbook](../development/ci.md), not a second workflow.
