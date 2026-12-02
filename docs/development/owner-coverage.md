# Rust owner-path coverage

Reviewers need to know which owner decisions a change still tests. Use LCOV to
find changed execution and the live suites to judge what the tests actually
assert. The [first unit/wire baseline](https://github.com/erp4us-org/erp4us/issues/133)
hit 337 of 2,093 lines on a different revision; it is historical context, not a
comparison target.

## What protects the critical paths

| Affected owner path | Existing CI evidence | Follow-up for gaps |
| --- | --- | --- |
| `erp4us-identity` and Master Data authorization, HTTP and scoped lookups | Compose `smoke.py`: rejects invalid tokens and missing grants; hides another tenant's or organization's Article and allows authorized isolated writes. | [#2](https://github.com/erp4us-org/erp4us/issues/2) records the resource-server scope; [#121](https://github.com/erp4us-org/erp4us/issues/121) tracks live identity image qualification. The synthetic issuer does not establish key rotation or managed memberships. |
| Master Data Article registration and outbox; Article Delivery and shared messaging | Compose `smoke.py --outbox`: persists one event and rolls back both writes on an outbox rejection. `delivery.py`: verifies broker outage, restart, duplicate delivery, quarantine and replay against real MongoDB and JetStream. | [#4](https://github.com/erp4us-org/erp4us/issues/4) owns delivery/recovery evidence and [#97](https://github.com/erp4us-org/erp4us/issues/97) owns the transport boundary, including production TLS/account isolation. |
| Inventory reservation and cancellation replay | Rust job `inventory.py`: competing owners cannot over-reserve; restart replay returns the same allocations; repeated cancellation releases no additional stock. Checks persisted reservation history and balances on a disposable MongoDB replica set. The Compose Sales-to-Inventory suite also tests broker delivery. | [#24](https://github.com/erp4us-org/erp4us/issues/24) owns ledger and reservation evidence beyond these fixtures. |
| Procurement shortage replay | Rust job `procurement.py`: concurrent/restarted processes return one draft, reject conflicting replay, and isolate equal shortage references. Checks the count of persisted drafts on a disposable MongoDB replica set. | [#92](https://github.com/erp4us-org/erp4us/issues/92) records the draft slice; [#23](https://github.com/erp4us-org/erp4us/issues/23) owns approval through receipt. The draft proof alone does not establish those later steps. |

`check.sh --guidance` runs an assertion guard against selected predicates in
these live suites. It detects when a selected predicate disappears even when
the owner call remains and coverage is unchanged. For example, replacing
`assert replayed == results` with `assert True` in `inventory.py` leaves the
replay calls intact but fails the guard. The guard checks assertion structure
and ignores formatting; it does not prove that the assertion is reached, that
its input is representative, or that its suite runs. CI's existing real
dependency steps and diff review provide that evidence. If a probe moves or is
rewritten equivalently, update the guarded predicate and show the replacement
live proof in the same PR.

## Affected-path policy

For changes to these owners, their shared identity/messaging code, or the
contracts, configuration, and fixtures that exercise them, compare the affected
packages and review the denial, rollback or replay checks in the table. Use the
PR base and the tested revision with the same toolchain, test filters, features
and instrumentation. For a PR merge tree, compare against that tree's base.
Inspect lost hits in affected files (account for moved lines and changed
denominators), and explain the loss or show equivalent or stronger evidence
before merge. Shared inputs can affect multiple owners. Record uncovered owner
behavior on the existing issues above. Existing CI impact selection and
required checks apply; there is no global coverage threshold or additional
runtime job on PRs.

## Collect comparable LCOV

Use the pinned workspace Rust toolchain, `llvm-tools-preview` and pinned
`cargo-llvm-cov` from `scripts/quality/install-tool.sh`. Run
`sh scripts/quality/owner-coverage.sh <output-directory>` once from each clean
checkout. When the base predates the script, invoke the script from the changed
checkout by absolute path while your working directory is the base checkout.
Use separate output directories and do not share profile data between trees.
To match CI, set `CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=0` and
`CARGO_PROFILE_TEST_DEBUG=0` for both runs.

The script runs the workspace tests once, then exports the workspace LCOV and
six package views from the same profiles. `source-commit.txt` identifies the
checkout and `SF` paths are relative to its root. Use `DA` records to inspect
the affected lines and `LH`/`LF` for context. Scheduled and manual runs of the
[existing CI coverage job](../../.github/workflows/ci.yml) retain the
`rust-workspace-coverage` artifact for 14 days. The report excludes external
dependencies and test sources by default. An absent file means there is no
source record to compare; it does not establish that the file has zero
executable lines. Execution counts alone do not prove which inputs were
denied, whether writes committed atomically, or whether delivery recovered.

### Optional Inventory live measurement

For a targeted live measurement, instrument the **existing** Inventory
replica-set suite instead of adding a second runtime pipeline. With Bash and a
working Docker daemon, run from the workspace root:

```bash
(
  set -e
  mkdir -p target
  export CARGO_TARGET_DIR
  CARGO_TARGET_DIR=$(mktemp -d "$PWD/target/inventory-live.XXXXXX")
  cargo llvm-cov show-env --sh --remap-path-prefix > "$CARGO_TARGET_DIR/coverage-settings.sh"
  source "$CARGO_TARGET_DIR/coverage-settings.sh"
  cargo build --locked -p inventory
  python3 tests/integration/inventory.py
  cargo llvm-cov report --locked --remap-path-prefix -p inventory --lcov \
    --output-path "$CARGO_TARGET_DIR/inventory-live.lcov"
)
```

Budget one separate instrumented build and the normal replica-set suite time.
Keep this result separate from the unit/wire LCOV. The suite profiles the
Inventory subprocesses and their real MongoDB operations, without exercising
JetStream, owner HTTP, or Procurement. Compose currently runs release images;
those binaries cannot contribute profiles to the unit/wire run. Keep using the
existing image, broker, and Compose results for those boundaries.
