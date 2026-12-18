# erp4us

![erp4us](docs/community/erp4us-mark.svg)

erp4us is a self-hosted, open-source ERP for small businesses. Our first use case
is a machine builder tracking orders from quotation to shipment. This repository
contains the Rust services behind the workspace. Ask the assistant what is missing
for an order, inspect the facts and confirm the next action. Each service checks
permissions and owns its data.

Early development: synthetic data only. To run the whole Workspace, use the
[installation guide](https://erp4us.org/docs/install/).

[Website](https://erp4us.org/) · [Deutsch](https://erp4us.org/de/) · [Workspace demos](https://erp4us.org/demos/)

## Run locally

Needs Docker with Compose v2, `openssl` and Python 3.

```sh
sh scripts/init-dev.sh                    # generates .env with local secrets
python3 tests/integration/identity_fixture.py   # local test signing key and grants
docker compose up --build -d
python3 tests/integration/smoke.py --restart
```

This starts the local backend on `127.0.0.1:8080`. `docker compose down` stops it.
See the [integration scenario](tests/integration/machine_builder.py) for the
quotation-to-shipment workflow.

## Develop

```sh
cargo build --workspace --locked
cargo test --workspace --locked
```

See [AGENTS.md](AGENTS.md) for the rules and checks, [docs/architecture.md](docs/architecture.md)
for the service boundaries and [`contracts/`](contracts) for the APIs and events.

See [Contributing](CONTRIBUTING.md) and the [roadmap](ROADMAP.md). Licensed under
[Apache-2.0](LICENSE): free to use and self-host, also for businesses, with no paid enterprise edition.
