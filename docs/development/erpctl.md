# erpctl operator CLI

The current build can initialize and inspect local deployment metadata and [validate release manifests](../specifications/platform-release-manifest.md). It does not install services, change the selected release, or reset data.

## Prepare a deployment on Linux

```sh
cargo build --locked --release -p erpctl --bin erpctl
target/release/erpctl --root "$HOME/erp4us-demo" init --profile demo --dry-run --output json
target/release/erpctl --root "$HOME/erp4us-demo" init --profile demo
target/release/erpctl --root "$HOME/erp4us-demo" config validate
target/release/erpctl --root "$HOME/erp4us-demo" config show --output json
```

By default, the directory is `/var/lib/erp4us` and the profile is `production`. Use an existing, operator-controlled parent directory outside any Git checkout. Run subsequent commands from the same operator account; the directory must be private and operator-owned. Do not select a path under a parent other users can rename or replace. New directories are created with at most mode `0700`. The program publishes `deployment.json` as a private file and does not replace existing configuration. Concurrent initializations select one identity. `--dry-run` performs the validation and emits an action without writing anything.

`production` uses only `stable`; `demo` and `development` default to `nightly` and accept `--channel` overrides. The stored random deployment ID is metadata, not authorization or proof of ownership of any Docker resource. A demo profile alone never grants reset rights. No secrets belong in `deployment.json`; `config show` outputs only the ID, profile and channel. Existing profiles cannot be converted by rerunning `init`.

All commands are non-interactive. JSON results go to stdout; execution errors with a stable `code` and a human-readable `message` go to stderr. Configuration commands add exit `7` for an uninitialized deployment and `8` for conflicting initialization. Exit `6` denotes malformed or unsafe configuration; exit `3` denotes file I/O failure.

## CI build

The existing Rust CI job compiles and exercises a Linux amd64 executable. On an explicitly dispatched CI run, a passing Rust job also saves it as `erpctl-linux-amd64-ci-only`. This archive is for review and diagnostics, not a signed platform release. It may exist even when a separate required check fails. Do not use it as an authorization or trust source, or deploy it to a public demo.
