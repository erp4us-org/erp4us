# erp4us

![erp4us](docs/community/erp4us-mark.svg)

**ERP by everyone, for everyone.** A free, open-source ERP for small businesses that you can host
yourself. Instead of searching through menus and tables, you ask: *"What is missing for order 42?"*
The assistant answers with the facts behind it and prepares the next step. You confirm.

> **Status: early development.** Do not use with real business data yet.
> Current goal: see the [roadmap](ROADMAP.md).

This repository holds the business services (Rust). Related repositories:

| Repository | Content |
|---|---|
| [erp4us-ui](https://github.com/erp4us-org/erp4us-ui) | Angular workspace |
| [erp4us-sdk](https://github.com/erp4us-org/erp4us-sdk) | Shared technical Rust libraries (identity, messaging, HTTP) |
| [erp4us-platform](https://github.com/erp4us-org/erp4us-platform) | Installation and operations (`erpctl`, Compose) |

## Run locally

Needs Docker with Compose v2, `openssl` and Python 3.

```sh
sh scripts/init-dev.sh                    # generates .env with local secrets
python3 tests/integration/identity_fixture.py   # local test signing key and grants
docker compose up --build -d
python3 tests/integration/smoke.py --restart
```

The API listens on `127.0.0.1:8080`. `docker compose down -v` deletes the database.
Further services are added with the `compose.*.yaml` overlays, for example
`docker compose -f compose.yaml -f compose.sales.yaml up --build -d`.

## Develop

```sh
cargo test --workspace --locked
```

See [AGENTS.md](AGENTS.md) for the rules and checks, [docs/architecture.md](docs/architecture.md)
for the service boundaries and [`contracts/`](contracts) for the APIs and events.

## Contribute

Business knowledge is as welcome as code: how does your company handle a customer ordering ten
units when only six are in stock? Share it in the
[discussions](https://github.com/erp4us-org/erp4us/discussions). See [CONTRIBUTING.md](CONTRIBUTING.md).

Licensed under [Apache-2.0](LICENSE). erp4us stays free to use and self-host, also for businesses.
There will never be a paid enterprise edition.
