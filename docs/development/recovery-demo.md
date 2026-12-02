# Synthetic Compose recovery demo

An operator can demonstrate that a fresh local installation can register an Article and recover its state into an empty peer. Reproduce the [Compose CI job](ci.md) on a fresh checkout of the revision under review, on a trusted machine with Docker Engine 28+, Compose v2, `openssl` and Python 3. Use only generated test data and no concurrent writers. Use unused loopback ports and a new project name.

```sh
export COMPOSE_PROJECT_NAME=erp4us-recovery-demo
export ERP4US_PORT=18080 ERP4US_RESTORE_PORT=18081
sh scripts/init-dev.sh
python3 tests/integration/identity_fixture.py
docker compose config --quiet
docker compose up --build --wait --wait-timeout 90
python3 tests/integration/smoke.py --restart --outbox --units --restore
```

The fixture checks the scoped Article API, rejects duplicate and forbidden requests, verifies persistence across a service restart and proves rollback when the outbox write fails. The recovery drill takes a logical `master_data` dump and starts a separate empty replica set on the same host. It checks that an invalid archive header is rejected before the target application starts, then restores the good dump. It compares Article counts and the known Article's ID, revision and full response, and verifies duplicate SKU rejection on the restored API. The source remains available and retains the observed Article and count. The drill reports backup and recovery rehearsal durations and cleans up its own target and temporary dump.

`docker compose down` stops the source and preserves its data. To delete the **disposable demo source only**, run `docker compose down -v` with the same project name.

## What this evidence covers

- The reported times are for a small synthetic dataset on one host. The writers are quiescent for the dump and comparison, so the drill shows no gap for the measured Article state. Changes made after the dump would need separate recovery. There is no production RTO/RPO, online backup, point-in-time recovery, or migration compatibility guarantee.
- The drill restores only Master Data. It does not coordinate JetStream, receipt storage, object storage, other service databases or identity state. The test reuses the generated local identity configuration. A rejected header is a format check; a partially applied or tampered bundle needs a different recovery test. See the [operator CLI rehearsal](erpctl.md) for its narrower, checksum-verified bundle.
- The demo stays on loopback with synthetic credentials and data. A public deployment, release publication and preview tagging all require separate maintainer decisions. See [#18](https://github.com/erp4us-org/erp4us/issues/18) and the [threat model](../architecture/threat-model.md).
