# erpctl operator CLI

The current build can initialize and inspect local deployment metadata, [validate release manifests](../specifications/platform-release-manifest.md), and install, back up and apply compatible signed upgrades to the loopback-only Master Data development stack. It does not install the complete business platform or reset data.

## Try a CI candidate without a checkout

In the repository's Actions tab, open a successful **CI** run on `main` and download `erpctl-linux-amd64-candidate-<commit>` from **Artifacts**. Extract the downloaded ZIP, then run these commands from its contents on Linux amd64:

```sh
cat source-commit.txt
sha256sum --check SHA256SUMS
tar -xzf erpctl-linux-amd64.tar.gz
./erpctl version --output json
```

Compare the recorded commit with the run's commit before using the binary. The checksum detects corruption, not authenticity. Use the candidate for development only: it expires after seven days, is not a signed release, and does not provide a platform manifest or images. Do not substitute the manual `ci-only` artifact for a gated candidate.

## Rehearse locally without release credentials

From a checkout containing `crates/erpctl`, use a disposable Linux amd64 development host with the repository's Rust toolchain, Docker Engine and its Compose plugin, Python 3, OpenSSL, and disk space for builds and image layers. The CLI uses the local Docker socket; only run the rehearsal where you are authorized to control that daemon.

```sh
cargo build --locked --release -p erpctl --bin erpctl
docker --host unix:///var/run/docker.sock build -f services/master-data/Dockerfile -t erp4us-erpctl-rehearsal:local .
python3 tests/integration/erpctl_install.py \
  --erpctl target/release/erpctl --master-data-image erp4us-erpctl-rehearsal:local
```

The script generates a temporary Ed25519 signer, synthetic identity fixtures and signed manifests, then pushes the locally built Master Data image to a temporary loopback registry. It exercises install and readiness, signed prefetch and update, recovery to the last committed release, and scoped backup and restore. It removes its disposable Compose projects, volumes and registry; local images and build cache can remain. The local build is just a fixture for this rehearsal: `erpctl install` itself consumes prebuilt digest-pinned images and does not build on the deployment host. No upstream release credentials, real customer data or public endpoint are needed.

## Command reference

Use `erpctl <command> --help` (or `erpctl <group> <command> --help`) for the installed binary's flags. For automation, pass an explicit `--root` and `--output json`; check the exit code before reading stdout. Readiness is an explicit gate with `status --require-ready`, not implied by a successful plain `status`.

| Commands | What they do |
|---|---|
| `version`, `init [--dry-run]`, `config validate`, `config show` | Identify the CLI and initialize or inspect non-secret local deployment metadata. |
| `doctor`, `status [--require-ready]` | Check local host prerequisites or inspect deployment state and loopback readiness, respectively. |
| `release validate <manifest>` | Inspect a local manifest. `--sha256` compares exact bytes; `--signature` with `--public-key` checks a detached signature. `--channel` and `--from` add compatibility constraints. |
| `release verify --manifest <manifest> --channel <channel>` | Verify a signed release statement and the exact manifest against an independently pinned trust policy, without accessing Docker. |
| `install [--dry-run]`, `start`, `stop`, `restart` | Install the signed development release or control its existing Compose project. |
| `update plan`, `update download [--dry-run]`, `update status [--recovery]` | Check a signed candidate, prefetch exact image digests, or inspect the last prefetch attempt or pending recovery record. |
| `update install` (`--dry-run` or `--yes`), `update recover --yes` | Apply an explicitly authorized compatible development update, or reconcile an interrupted update to the last committed release. |
| `backup create`, `backup list`, `backup verify <bundle>`, `backup restore <bundle> --yes` | Create, list, verify or restore a Master Data backup. Restore requires a separate empty deployment on the exact same release. |

## Prepare a deployment on Linux

```sh
target/release/erpctl --root "$HOME/erp4us-dev" init --profile development --dry-run --output json
target/release/erpctl --root "$HOME/erp4us-dev" init --profile development
target/release/erpctl --root "$HOME/erp4us-dev" config validate
target/release/erpctl --root "$HOME/erp4us-dev" config show --output json
target/release/erpctl --root "$HOME/erp4us-dev" doctor --output json
```

By default, the directory is `/var/lib/erp4us` and the profile is `production`. Use an existing, operator-controlled parent directory outside any Git checkout. Run subsequent commands from the same operator account; the directory must be private and operator-owned. Do not select a path under a parent other users can rename or replace. New directories are created with at most mode `0700`. The program publishes `deployment.json` as a private file and does not replace existing configuration. Concurrent initializations select one identity. `--dry-run` performs the validation and emits an action without writing anything.

`production` uses only `stable`; `demo` and `development` default to `nightly` and accept `--channel` overrides. The stored random deployment ID is metadata, not authorization or proof of ownership of any Docker resource. A demo profile alone never grants reset rights. No secrets belong in `deployment.json`; `config show` outputs only the ID, profile and channel. Existing profiles cannot be converted by rerunning `init`.

All commands are non-interactive. JSON results go to stdout; execution errors with a stable `code` and a human-readable `message` go to stderr. Configuration commands add exit `7` for an uninitialized deployment and `8` for conflicting initialization. Exit `6` denotes malformed or unsafe configuration; exit `3` denotes file I/O failure.

`doctor` validates the configuration, probes the Compose plugin and checks access to the local Docker socket at `/var/run/docker.sock`. It ignores a selected remote Docker context, uses bounded probes and does not print Docker output. A Docker check failure exits `9`. A successful result establishes host access only, not installation or application readiness.

## Install the development stack

Initialize an operator-controlled root with `--profile development`. Provide the existing Master Data OIDC policy and public JWKS as `.dev-auth/identity-policy.json` and `.dev-auth/issuer-jwks.json` under that root. The directory must be private; files must be owned by the operator, readable by the service container, and not writable by other users. Only use synthetic credentials and records. Development identity fixtures are never appropriate for production or public demos.

Provision `TRUST_POLICY` (a policy file path) and `TRUST_SHA256` (the current pin from independent trusted operator configuration). Use the [signed release statement and trust policy](../rfc/platform-release-trust.md) for all operations that take in release artifacts. Older raw `.sig` files and `--public-key` remain usable with `release validate` only; issue a statement over the original manifest bytes to use an existing release with this workflow. Never derive the trusted pin from the download being considered.

```sh
erpctl release verify --channel nightly --manifest release.json --signature release.statement.json \
  --trust-policy "$TRUST_POLICY" --trust-sha256 "$TRUST_SHA256" --output json
erpctl --root "$HOME/erp4us-dev" install --manifest release.json --signature release.statement.json \
  --trust-policy "$TRUST_POLICY" --trust-sha256 "$TRUST_SHA256" --port 8080 --dry-run --output json
```

The manifest must name exactly `mongo` and `master-data` with immutable digests. Remove `--dry-run` to fetch these images and run the fixed Compose model (no host builds). The installer generates local database credentials in private files, uses a project ID derived from the deployment UUID, and reports success only after the loopback Master Data readiness endpoint responds. It refuses the `demo` and `production` profiles. This path does not install NATS, Keycloak, UI, inventory or procurement, and there is no public demo or supported production release.

An exclusive host lock protects the install. If a pull, start or readiness check fails, the same signed manifest and port can be retried; the intent prevents silently replacing the initial version or changing ports. `erpctl status --output json` distinguishes `not_installed`, `install_incomplete`, `installed` and `recovery_required`; it also probes current loopback readiness after a completed install. Exit `8` includes lock or release conflicts and recovery requirements; `9` reports an orchestration/readiness failure. The installer does not remove any data on failure. Uninstall is not implemented.

After installation, `erpctl stop`, `erpctl start`, and `erpctl restart` use the same local lock and recorded Compose project. They neither pull images nor create or delete containers and volumes. `start` and `restart` wait for the service to become ready. If a container has been removed out of band, repair with the original signed `install` inputs rather than assuming `start` recreates it.

For a host observer, `erpctl status --require-ready --output json` exits nonzero when the installation is absent, unavailable or requires recovery. Unlike `doctor`, this command does not need Docker access. It only inspects local deployment metadata and the loopback readiness endpoint, not the health of the full platform.

## Back up and restore Master Data

```sh
erpctl --root "$SOURCE_ROOT" backup create --output json
erpctl --root "$SOURCE_ROOT" backup list
erpctl backup verify "$BUNDLE"
erpctl --root "$TARGET_ROOT" backup restore "$BUNDLE" --yes
```

Set `BUNDLE` to the absolute bundle path reported by `backup create`. Backups cover **only** the `master_data` MongoDB database in the development profile. `create` holds the deployment lock, stops the sole Master Data writer, archives the database, and resumes the service. Run it on a ready stack and allow for service downtime and local disk usage. If the process or host is interrupted before resumption, check `status` and use `start` to resume the source; staging directories are not listed as backups.

Bundle metadata records the exact signed manifest hash, originating deployment, archive size, and SHA-256. `verify` checks byte integrity offline, not authenticity, business correctness, or recoverability; use only operator-trusted bundles. Treat the archive as sensitive, keep its files and directory private and owner-controlled, and manage off-host copies, available disk space and retention separately. The local bundle is not encrypted.

Install the exact same signed release under a different development root before restoring. An empty target may contain indexes but must contain no documents. `restore` requires `--yes`, refuses the originating deployment and mismatched releases, and never drops collections or overwrites an existing deployment. If a restore can have applied only partially, `status` reports `recovery_required` and `erpctl` refuses to start, restart or reinstall it. Keep the affected deployment stopped, retain it for operator investigation, and repeat the restore against a fresh target. Do not remove the marker to bypass this safeguard. This is not a production backup, an in-place rollback, or a full-platform recovery procedure.

## Deployment and update strategy

The signed [platform manifest](../specifications/platform-release-manifest.md) selects the exact images and admissible upgrade paths together. The local Compose provider owns its projects and persistent data; do not point this workflow at the Compose quickstart's existing containers or edit the generated deployment files. Retain the exact source and candidate manifest/statement pairs and the previous Master Data image until the update and any recovery are resolved. Releases and the current trust pin must be supplied by the operator; no automatic channel discovery, migration, demo reset, or full-platform rollout is available.

```mermaid
flowchart TD
    plan[Verify and plan signed candidate] --> prefetch[Prefetch candidate digests]
    prefetch --> backup[Pause local clients and make a verified backup]
    backup --> marker[Authorize update and write recovery marker]
    marker --> deploy[Replace Master Data only]
    deploy --> ready{Loopback ready?}
    ready -->|Yes| commit[Commit new release and clear marker]
    ready -->|No or interrupted| recover[Reconcile last committed release]
```

### Plan and download

```sh
erpctl --root "$HOME/erp4us-dev" update plan --from "$INSTALLED_VERSION" \
  --manifest candidate.json --signature candidate.statement.json \
  --trust-policy "$TRUST_POLICY" --trust-sha256 "$TRUST_SHA256" --output json
```

Supply the actual installed version; this command does not detect it. Planning verifies the signed candidate for the registered channel, then checks the running CLI version, host architecture and declared direct upgrade path. JSON reports the source, target, declared backup or downtime policy, and digest-pinned images. `same_version` means the input version matches; it does not prove what bytes are on the host. A plan neither authorizes deployment nor checks disk space, the registry, backups or readiness.

On an installed development stack, `update download` reads the installed release record instead of accepting `--from`:

```sh
erpctl --root "$HOME/erp4us-dev" update download --manifest candidate.json --signature candidate.statement.json \
  --trust-policy "$TRUST_POLICY" --trust-sha256 "$TRUST_SHA256" --dry-run --output json
```

Remove `--dry-run` to pull the exact image digests for the host architecture through the local Docker daemon. An exact match with the installed release is a no-op; reusing the installed version with different signed content is rejected. A download takes the deployment lock and never restarts services or changes the installed release. If a pull fails, Docker may retain images or layers that it already fetched; retry the same signed release after resolving the error. This command does not reserve disk space, guarantee cache retention, perform migrations or apply an upgrade.

`erpctl update status --output json` reports the latest download attempt from private local metadata, or `null` if there has been no attempt. `started` means the outcome was not recorded: a download may still be running, or it may have been interrupted. Retry with `update download` and the signed candidate; the lock prevents overlapping attempts. `failed` records a pull failure, and `downloaded` records successful pulls, not an installed version or current cache contents. A dry run and an exact same-release no-op leave the previous record unchanged.

### Apply and recover

```sh
erpctl --root "$HOME/erp4us-dev" update install \
  --source-manifest installed.json --source-signature installed.statement.json \
  --manifest candidate.json --signature candidate.statement.json \
  --trust-policy "$TRUST_POLICY" --trust-sha256 "$TRUST_SHA256" --dry-run
```

The source must match the installed manifest and digests exactly. Both manifests must verify against the same current policy, which can authorize two different keys during rotation. The candidate must declare a direct upgrade with `migration: none`, keep the exact MongoDB image, and keep the declared schema, protocol and demo dataset versions. This path is strictly development-only and does not infer schema compatibility from an image. Stop local writers, take a verified backup, then replace `--dry-run` with `--yes`.

The command pulls the candidate, requires the current Master Data image to be available locally for recovery, and writes a durable recovery marker before draining and replacing only Master Data. MongoDB, its volume, and the original install intent stay unchanged. The update commits the new release record only after loopback readiness. Readiness is not a full business smoke test. Do not prune the previous image during the operation.

If `erpctl status` reports `recovery_required` after an update, stop local clients and make sure no previous Compose/Docker operation is still running. Run `erpctl update recover --yes` against the same deployment root. Recovery reconciles Master Data to the last release recorded as committed. If interruption happened after committing the new release, that release is retained; otherwise the prior image is restored. The marker is cleared only after readiness. Do not remove the marker by hand. This is not a general rollback to arbitrary older releases, a migration mechanism, or a production maintenance gate.

Use `erpctl update status --recovery --output json` to inspect the marker without Docker access or changing the deployment. It returns `null` when no update marker exists, or `release_record` (`source` or `target`), the `platform_version` that recovery would reconcile to, and `last_checkpoint`. A checkpoint records the last step prepared durably, not whether that step finished: `draining`, `deploying`, `verifying`, `committing`, or `recovering`. Older markers report a `null` checkpoint. Recovery still relies on the committed release record, not on the checkpoint. Do not downgrade erpctl while an operation is pending. A marker can also be present during an actively running update. This reads local records, not the live containers, and does not authorize recovery or report a separate interrupted restore.

## CI build

The existing Rust CI job compiles and exercises a Linux amd64 executable. On an explicitly dispatched CI run, a passing Rust job also saves it as `erpctl-linux-amd64-ci-only`. This archive is for review and diagnostics, not a signed platform release. It may exist even when a separate required check fails. Do not use it as an authorization or trust source, or deploy it to a public demo.
