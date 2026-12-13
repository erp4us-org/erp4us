# erp4us

![erp4us mark: connected modules forming a four](docs/community/erp4us-mark.svg)

erp4us aims to make business software composable: organizations should be able to run their own ERP and combine independently maintained business services without handing over their data or depending on any particular cloud or AI provider. People and agents operate on the same business commands, under the same authorization and audit rules. An open protocol and semantic models make those commands discoverable without exposing a service's database.

**Status: integration preview, not an ERP release.** Master Data accepts verified OAuth access tokens and enforces tenant and organization grants. The [First Working ERP integration](docs/development/first-working-erp.md) adds an isolated Keycloak demo login and a stored NovaMotion bill-of-materials preview. The full customer-order-to-shipment process is not yet available. Do not deploy publicly or use real business data. Project materials are licensed under [Apache-2.0](LICENSE).

## Public repository map

The initial extraction under [migration #190](https://github.com/erp4us-org/erp4us/issues/190) has landed in the following repositories:

| Repository | Responsibility |
| --- | --- |
| [erp4us](https://github.com/erp4us-org/erp4us) | Business services, architecture, requirements and roadmap |
| [erp4us-ui](https://github.com/erp4us-org/erp4us-ui) | Angular workspace, design system and browser tests |
| [erp4us-sdk](https://github.com/erp4us-org/erp4us-sdk) | Technical Rust crates and shared protocol compatibility |
| [erp4us-platform](https://github.com/erp4us-org/erp4us-platform) | Public orchestration, integration and lifecycle tooling |

See the [project website](https://erp4us.org) for the public entry point. **Development ownership:** implement new Angular features in the UI repository, technical crate and envelope changes in the SDK repository, and public orchestration/lifecycle changes in Platform. Keep business APIs and domain schemas with their owning services here. The legacy monorepo UI, local crates and Compose/erpctl paths remain compatibility copies while their consumers and open PRs are reconciled; do not make competing feature edits to them. The backend consumes the SDK through immutable Cargo Git revisions and a committed lockfile; crates.io is deferred.

The public [Platform cutover checklist](https://github.com/erp4us-org/erp4us-platform/blob/0c671f6dc71d4f42eaf141c26f00c944b66c387e/docs/migration/cutover-checklist.md) and [runtime proof PR](https://github.com/erp4us-org/erp4us-platform/pull/11) record a tested source-build integration baseline across the four repositories. Follow the [Platform README](https://github.com/erp4us-org/erp4us-platform/blob/main/README.md) for its disposable development rehearsal, and the [UI](https://github.com/erp4us-org/erp4us-ui/blob/main/README.md) and [SDK](https://github.com/erp4us-org/erp4us-sdk/blob/main/README.md) READMEs for standalone development and tests. Full public artifact-only distribution remains tracked in [#144](https://github.com/erp4us-org/erp4us/issues/144); no production release or source-path retirement is claimed.

## Run the first slice

Prerequisites: Docker Engine 28+ or Docker Desktop with Compose v2, `openssl`, and Python 3 for the smoke test. From the repository root:

```sh
sh scripts/init-dev.sh
python3 tests/integration/identity_fixture.py
docker compose up --build -d
python3 tests/integration/smoke.py --restart
```

The fixture generates a machine-local test signing key and synthetic grants, not an identity provider. The smoke test exercises token verification, scope isolation and service restart. The request contract is in [OpenAPI](contracts/openapi/master-data-v1.yaml); see [Identity integration](docs/development/identity.md) for a self-hosted provider configuration. The API listens on `127.0.0.1:8080`; export `ERP4US_PORT` before starting Compose and running the smoke test to use a different port. `docker compose down` preserves the database; `docker compose down -v` **deletes** it. Keep `.env` with the volume: regenerating it does not rotate existing MongoDB credentials.

Workspace consumers can read optional account, tenant and company labels from [`GET /v1/session`](contracts/openapi/master-data-v1.yaml). See the [owner configuration guide](docs/development/identity.md#optional-session-company-and-tenant-labels) for the synthetic NovaMotion six-company mapping, neutral fallbacks and rollback.

Use the pinned Rust toolchain for `cargo test --locked`, `cargo fmt --all -- --check`, and `cargo clippy --workspace --all-targets --locked -- -D warnings`. For contracts, install `tests/contracts/requirements.txt` in a Python virtual environment and run `python tests/contracts/check.py`.

Compose initializes a single-member MongoDB replica set for transactions. An existing demo volume can be reused with its original `.env`; take a logical dump before upgrading. Existing articles are not backfilled. To roll back, restore that dump into a fresh volume on the old Compose configuration rather than reusing the replica-set volume.

The Compose CI job also runs the smoke test with `--outbox --units --restore` and the separate partner integration test (`tests/integration/partners.py`). The [synthetic recovery demo](docs/development/recovery-demo.md) reproduces the clean bootstrap, restart and restore checks and explains what they cover.

The demo API also supports registering and fetching units of measure (for example `EA` for pieces). Submit `{"code":"EA"}` to `POST /v1/units:register` with a scoped access token and use its `Location` header to fetch the unit. Codes are local to the tenant and organization; a code does not imply a conversion factor or a universal catalog entry. This does not yet link units to articles or perform quantity calculations.

### Try event delivery

With a fresh demo `.env` generated by `scripts/init-dev.sh`, run:

```sh
docker compose -f compose.yaml -f compose.delivery.yaml up --build -d
python3 tests/integration/delivery.py
docker compose -f compose.yaml -f compose.delivery.yaml down
```

The delivery check deliberately stops the broker, forces receipt writes to fail, and replays a synthetic event. Do not run it against a shared stack. If you have an older `.env`, keep its existing credentials and append independently generated `openssl rand -hex 32` values for any missing keys required by the Compose overlays. See `scripts/init-dev.sh` for the list. Neither the broker nor MongoDB is published to the host.

See the [heartbeat operations guide](infrastructure/nats/README.md#revisioned-relay-heartbeat-local-reference) to query or change the relay heartbeat without rebuilding the service. Read the [NATS wire specification](docs/specifications/nats-messaging.md) and the [cutover runbook](infrastructure/nats/README.md#cutover-from-articles) before upgrading a stack with an `ARTICLES` stream. On the demo stack, after fixing a receipt persistence failure, take the numeric suffix from the retry-exhausted quarantine `_id` (`ERP4US_BUSINESS_EVENTS_V1:<sequence>`) and run:

```sh
docker compose -f compose.yaml -f compose.delivery.yaml run --rm --no-deps article-replay replay SEQUENCE
```

Replace `SEQUENCE` with the numeric sequence. A successful command confirms publication, not receipt. Look up the original message ID in `article_receipts.receipts` to confirm processing. The successful registration response's `traceparent` correlates the HTTP request with the stored event and receipt. See [ADR 0002](docs/adr/0002-at-least-once.md) for limits.

## Try the local Angular workspace (legacy compatibility path)

For new UI development use the [standalone Angular workspace](https://github.com/erp4us-org/erp4us-ui). The commands below reproduce the retained monorepo preview only; they do not include new standalone features.

With the Compose slice above running, use Node 24 (pinned in `ui/.nvmrc`):

```sh
cd ui
npm ci
npm start
```

From the repository root, run `python3 tests/integration/identity_fixture.py token` to mint a short-lived local access token. Open **http://127.0.0.1:4200/**, choose **Local demo access**, paste the token into the password field, and select **Use for this session**. It lives in memory until reload; do not share it. In **Products**, register a synthetic article, then use the returned ID to retrieve it. Products cannot yet be browsed as a list, edited or deleted. Theme, language and density settings do not store business data or credentials.

The Angular development server forwards `/v1/` to the loopback API. If you changed the API port in `.env`, start the UI with `ERP4US_PORT=<port> npm start`. This is a local preview on the existing demo auth contract, not the planned registry-driven UI or an OIDC login. From `ui/`, `npm run build` creates the static bundle; `npx playwright install chromium` and `npm run test:e2e` exercise the UI against the running demo API with synthetic data.

See the [UI component guide](ui/README.md), [architecture decision](docs/adr/0004-ui-foundation.md) and [UI requirements](docs/requirements/ui-foundation.md).

## Function-oriented development previews

- The [standalone UI Article search](https://github.com/erp4us-org/erp4us-ui/pull/11) consumes the scoped [Master Data search API](https://github.com/erp4us-org/erp4us/pull/222). It supports deterministic exact SKU/name reads with an authorized organization, not unrestricted search, writes or a general AI prompt.
- The [Solution Designer discovery draft](contracts/proposals/solution-discovery-draft-v1.md) includes synthetic examples and offline validation. It does not configure or activate an ERP instance.
- Follow [#189](https://github.com/erp4us-org/erp4us/issues/189), [#191](https://github.com/erp4us-org/erp4us/issues/191) and [#192](https://github.com/erp4us-org/erp4us/issues/192) for the ongoing solution design, workspace and intent-first roadmap.

## Help shape the first workflow

The local demo API can register a business partner with `POST /v1/partners:register` and retrieve it from the response's `Location`. For example, send `{"code":"BP-100","name":"Example Trading","roles":["customer","supplier"]}` with a scoped access token. Both roles refer to the same partner ID. Partner codes are unique within the tenant and organization. This slice does not yet support role changes or addresses.

- **Try the quickstart above.** Could you register and retrieve an article on your machine? If a step failed, [report where you got stuck](https://github.com/erp4us-org/erp4us/issues/new?template=bug.md) with your OS, Docker version and the first failing step. Leave out credentials and use synthetic data.
- **Bring an ERP example.** Suppose a customer orders ten units but only six are available. What should the salesperson see, and who decides what happens to the remaining four? Add an anonymized example and the outcome you would expect to the [order-to-procurement discussion in issue #16](https://github.com/erp4us-org/erp4us/issues/16).

Feedback and focused pull requests are welcome. See [Contributing](CONTRIBUTING.md) for the checks and commit sign-off.

## Get oriented

- [Architecture and service boundaries](docs/architecture/baseline.md) · [Threat model](docs/architecture/threat-model.md) · [Decisions](docs/adr/0001-independent-services.md)
- [erpctl development rehearsal, command reference and update runbook](docs/development/erpctl.md)
- [Open Business Service Protocol and semantic model](docs/specifications/business-service-protocol.md) · [Roadmap](ROADMAP.md)
- [Contributing](CONTRIBUTING.md) · [Coding agent guidance](AGENTS.md) · [Governance](GOVERNANCE.md) · [Security reporting](SECURITY.md)
