# erpctl operator CLI

The current build can initialize and inspect local deployment metadata, [validate release manifests](../specifications/platform-release-manifest.md), install the loopback-only Master Data development stack and plan a signed upgrade. It does not install the complete business platform, apply upgrades, or reset data.

## Prepare a deployment on Linux

```sh
cargo build --locked --release -p erpctl --bin erpctl
target/release/erpctl --root "$HOME/erp4us-demo" init --profile demo --dry-run --output json
target/release/erpctl --root "$HOME/erp4us-demo" init --profile demo
target/release/erpctl --root "$HOME/erp4us-demo" config validate
target/release/erpctl --root "$HOME/erp4us-demo" config show --output json
target/release/erpctl --root "$HOME/erp4us-demo" doctor --output json
```

By default, the directory is `/var/lib/erp4us` and the profile is `production`. Use an existing, operator-controlled parent directory outside any Git checkout. Run subsequent commands from the same operator account; the directory must be private and operator-owned. Do not select a path under a parent other users can rename or replace. New directories are created with at most mode `0700`. The program publishes `deployment.json` as a private file and does not replace existing configuration. Concurrent initializations select one identity. `--dry-run` performs the validation and emits an action without writing anything.

`production` uses only `stable`; `demo` and `development` default to `nightly` and accept `--channel` overrides. The stored random deployment ID is metadata, not authorization or proof of ownership of any Docker resource. A demo profile alone never grants reset rights. No secrets belong in `deployment.json`; `config show` outputs only the ID, profile and channel. Existing profiles cannot be converted by rerunning `init`.

All commands are non-interactive. JSON results go to stdout; execution errors with a stable `code` and a human-readable `message` go to stderr. Configuration commands add exit `7` for an uninitialized deployment and `8` for conflicting initialization. Exit `6` denotes malformed or unsafe configuration; exit `3` denotes file I/O failure.

`doctor` validates the configuration, probes the Compose plugin and checks access to the local Docker socket at `/var/run/docker.sock`. It ignores a selected remote Docker context, uses bounded probes and does not print Docker output. A Docker check failure exits `9`. A successful result establishes host access only, not installation or application readiness.

## Install the development stack

Initialize an operator-controlled root with `--profile development`. Provide the existing Master Data OIDC policy and public JWKS as `.dev-auth/identity-policy.json` and `.dev-auth/issuer-jwks.json` under that root. The directory must be private; files must be owned by the operator, readable by the service container, and not writable by other users. Only use synthetic credentials and records. Development identity fixtures are never appropriate for production or public demos.

```sh
erpctl --root "$HOME/erp4us-dev" install --manifest release.json --signature release.sig \
  --public-key "$TRUSTED_RELEASE_PUBLIC_KEY" --port 8080 --dry-run --output json
```

The manifest must name exactly `mongo` and `master-data` with immutable digests. Remove `--dry-run` to fetch these images and run the fixed Compose model (no host builds). The installer generates local database credentials in private files, uses a project ID derived from the deployment UUID, and reports success only after the loopback Master Data readiness endpoint responds. It refuses the `demo` and `production` profiles. This path does not install NATS, Keycloak, UI, inventory or procurement, and there is no public demo or supported production release.

An exclusive host lock protects the install. If a pull, start or readiness check fails, the same signed manifest and port can be retried; the intent prevents silently replacing the initial version or changing ports. `erpctl status --output json` distinguishes `not_installed`, `install_incomplete` and `installed`; it also probes current loopback readiness after a completed install. Exit `8` reports a lock or release conflict; `9` reports an orchestration/readiness failure. The installer does not remove any data on failure. Automatic recovery, safe upgrades and uninstall are separate work.

Maintainers can rehearse the path against a disposable Docker host: after building `erpctl` and a synthetic Master Data image, run `python3 tests/integration/erpctl_install.py --erpctl target/release/erpctl --master-data-image <local-image>`. The rehearsal uses a loopback registry and an ephemeral signer; it does not publish an artifact.

After installation, `erpctl stop`, `erpctl start`, and `erpctl restart` use the same local lock and recorded Compose project. They neither pull images nor create or delete containers and volumes. `start` and `restart` wait for the service to become ready. If a container has been removed out of band, repair with the original signed `install` inputs rather than assuming `start` recreates it.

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

## Plan an update

```sh
erpctl update plan --from 0.1.0 --manifest release.json --signature release.sig \
  --public-key "$TRUSTED_RELEASE_PUBLIC_KEY" --output json
```

Use the independently provisioned public key and supply the actual installed version; this command does not detect it. Planning requires a valid signature and checks the registered channel, running CLI version, host architecture and declared direct upgrade path. JSON reports the source, target, declared backup or downtime policy, and digest-pinned images. `same_version` means the input version matches; it does not prove what bytes are on the host. A plan neither authorizes deployment nor checks disk space, the registry, backups or readiness.

On an installed development stack, `update download` reads the installed release record instead of accepting `--from`:

```sh
erpctl --root "$HOME/erp4us-dev" update download --manifest release.json --signature release.sig \
  --public-key "$TRUSTED_RELEASE_PUBLIC_KEY" --dry-run --output json
```

Remove `--dry-run` to pull the exact image digests for the host architecture through the local Docker daemon. An exact match with the installed release is a no-op; reusing the installed version with different signed content is rejected. A download takes the deployment lock and never restarts services or changes the installed release. If a pull fails, Docker may retain images or layers that it already fetched; retry the same signed release after resolving the error. This command does not reserve disk space, guarantee cache retention, perform migrations or apply an upgrade.

`erpctl update status --output json` reports the latest download attempt from private local metadata, or `null` if there has been no attempt. `started` means the outcome was not recorded: a download may still be running, or it may have been interrupted. Retry with `update download` and the signed candidate; the lock prevents overlapping attempts. `failed` records a pull failure, and `downloaded` records successful pulls, not an installed version or current cache contents. A dry run and an exact same-release no-op leave the previous record unchanged.

## CI build

The existing Rust CI job compiles and exercises a Linux amd64 executable. On an explicitly dispatched CI run, a passing Rust job also saves it as `erpctl-linux-amd64-ci-only`. This archive is for review and diagnostics, not a signed platform release. It may exist even when a separate required check fails. Do not use it as an authorization or trust source, or deploy it to a public demo.
