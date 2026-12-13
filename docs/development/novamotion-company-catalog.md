# NovaMotion v2 company catalogs

The Master Data owner provides an opt-in synthetic profile for catalog readers,
partner stewards, and buyers. It seeds six separate company organizations in the
existing NovaMotion tenant. The [v1 order scenario](novamotion-order-scenario.md)
continues to use its original organization and fixtures.

On a fresh, disposable development Compose project, start Master Data from the
same Backend source revision as the seed binary, then run:

```sh
# Use the assigned COMPOSE_PROJECT_NAME, or an unused project name locally.
export COMPOSE_FILE=compose.yaml:compose.manufacturing.yaml
sh scripts/init-dev.sh
ERP4US_TEST_NOVAMOTION_V2=1 python3 tests/integration/identity_fixture.py
docker compose up --build -d master-data
docker compose run --rm -T -e ERP4US_NOVAMOTION_PROFILE=v2 master-data-catalog-seed
python3 tests/integration/novamotion_companies.py
```

The existing seed entry point still selects v1 by default. Choose v2 with
`ERP4US_NOVAMOTION_PROFILE=v2`; both versions require the existing disposable
catalog profile guard.
Totals span all six v2 organizations and exclude v1. Pass `-e KEY=value`
before the seed service name and pass the same total to the verifier:

| Entity | Seed variable | Verifier option | Default | Supported total |
|---|---|---|---:|---:|
| Articles | `ERP4US_NOVAMOTION_ARTICLES` | `--articles` | 120 | 6–10,000 |
| Customers | `ERP4US_NOVAMOTION_CUSTOMERS` | `--customers` | 24 | 6–500 |
| Suppliers | `ERP4US_NOVAMOTION_SUPPLIERS` | `--suppliers` | 24 | 6–250 |

At 500 customers the first two companies get 84 each and the others 83 each;
at 250 suppliers the first four get 42 each and the others 41 each. The
[fixture](../../services/master-data/src/novamotion-companies-v2.json) defines
the company scopes, markets, Article families and original partner names. Each
company retains its original customer and supplier IDs, names and codes.
Additional partners have deterministic names and business codes and use the
existing partner profile for fictional addresses, local currency, language and
payment days. The original partners retain their original payloads without a
profile. No supplier or customer is shared across company scopes.

Article names carry the description because the owner has no separate field.
Each company receives one registered unit. Goods Articles use existing
stock/purchase/sales unit roles with `EA` and increment `1`. Services uses the
registered `H` unit in its catalog scope; there is no non-stock Article unit
binding in the owner. Its service Articles have no stock-unit roles and need
no warehouse or Inventory service.

| Organization | Catalog example | Article SKU prefix | Default | At 10,000 |
|---|---|---|---:|---:|
| NovaMotion Automation | Enclosed linear actuator for washdown conveyors | `NM2-AUT-` | 20 | 1,667 |
| NovaMotion Timber | Kiln-dried spruce stud for interior framing | `NM2-TIM-` | 20 | 1,667 |
| NovaMotion Trading | Stackable Euro tote for parts distribution | `NM2-TRD-` | 20 | 1,667 |
| NovaMotion Services | Remote commissioning consultation for conveyor controls | `NM2-SVC-` | 20 | 1,667 |
| NovaMotion Components USA | Hardened locating pin for welding fixtures | `NM2-USA-` | 20 | 1,666 |
| NovaMotion Manufacturing China | Welded steel base for modular production lines | `NM2-CHN-` | 20 | 1,666 |
| **Total** | | | **120** | **10,000** |

### Scoped reads and reset

The verifier walks `/v1/articles` and `/v1/partners` using `limit` and
`next_after` in each authorized scope. It also checks direct reads (including
the unit and a sample goods Article unit-role revision), prints observed counts
and hashes the returned catalog data. Each reader is denied partner
registration and access with a neighbor company's scope (`403`); looking up
that company's IDs within the reader's own scope returns `404`. The synthetic
issuer is for developer tests.

Rerun the same command after interruption or to verify replay. Each Article
uses the owner transaction for its record and registration event. Other records
are inserted separately, so a failed seed may be incomplete; replay resumes
without duplicating those records or overwriting later owner revisions.
Totals distribute the remainder in fixture order; scaling up extends existing
identities. Scaling down does not remove rows. To restore the original state,
run `docker compose down --volumes` for this disposable project, then start
Master Data, verify `--empty`, seed and compare the verifier output. The same
counts and catalog identities are expected on clean runs; generated outbox
message IDs are local to each fresh store.

### Supplier catalog references and quote drafts

After seeding Master Data, start Procurement with the optional synthetic
review-key overlay, then seed the sample via the two owners' HTTP APIs. Reuse
an existing Procurement image for the selected source revision, or build it
once with `docker compose build procurement` after setting `COMPOSE_FILE`:

```sh
export COMPOSE_FILE=compose.yaml:compose.delivery.yaml:compose.manufacturing.yaml:compose.procurement.yaml:tests/integration/compose.novamotion-v2.yaml
docker compose up --no-build -d master-data procurement
python3 tests/integration/novamotion_supplier_quotes.py --seed
python3 tests/integration/novamotion_supplier_quotes.py
```

The sample uses one supplier catalog reference and one immutable quote draft per
selected goods Article: 4 per goods company by default (20 total), or up to
20 per goods company (100 total) with `--per-company 20` on both commands.
The requested sample needs at least that many seeded Articles and suppliers
in each goods company. Quantity and price basis use `EA`; the owner computes the
exact line amount and stores the supplier and Article unit-role revision
snapshots. The Services company has no stock-backed quote sample.

The driver imports stable scoped supplier references into Master Data, then
reads, previews, and saves Procurement drafts by an ID derived from the company
and quote reference. An interrupted run resumes at the missing draft; a rerun
checks the existing receipt and leaves it intact. A mismatch with the fixture
or current owner evidence fails verification. Use `--empty` after wiping
the disposable project and restarting both owners to verify those same keys are
absent. The verifier checks the expected keys directly because there is no
general draft list or bulk save on this path. The sample size is bounded for
the separate owner operations; a 5,000-quote import and its runtime cost are
unverified.

Configured-unit drafts freeze a revision of the Article's unit roles; they
have no in-place quote amendment API. The existing Procurement owner tests
exercise role revisions and verify that drafts retain the reviewed snapshot.
Proposal term revisions require a real material plan/proposal and are outside
this catalog sample.

### Platform intake

Use the reviewed Backend source revision for both the owner and its seed
binary. The current [Keycloak preview provisioning](identity.md) binds readers
to the legacy organization; it does not provision v2 memberships or a
six-company selector. Backend authorization already supports separate grants
per verified subject and organization. The smallest compatible Platform change
is opt-in provisioning for real demo-realm subjects with scoped Master Data
read grants and the matching scope choices, using the existing identity policy
format. This seed does not provision identities, organization resources,
cross-tenant grants, or intercompany relationships. Access to the saved drafts
also needs scoped Procurement read grants and a Platform path to read those
drafts by ID.

### Automation Sales admission

After seeding the v2 Master Data profile with at least two Articles and two
customers in Automation, use the existing Manufacturing BOM create operation
to author `NM2-AUT-00002/A` with two `NM2-AUT-00001` per piece, as in
[Platform #145](https://github.com/erp4us-org/erp4us-platform/pull/145).
The author needs `manufacturing.bom-revision.create` and
`master-data.article.read` in Automation. The recipe supports planning and
does not itself supply a unit price.

On the disposable synthetic stack, run the Manufacturing owner command using
the same reviewed Manufacturing image and its own database role. The existing
compatibility Compose seed service supplies that role and the NovaMotion tenant:

```sh
docker compose -f compose.yaml -f compose.manufacturing.yaml run --rm -T \
  -e ERP4US_SEED_ORGANIZATION=feb9ba8d-4caa-458d-9f07-fa3aa38e2ea1 \
  manufacturing-seed seed-preview-automation-product
```

Platform can invoke the same `manufacturing seed-preview-automation-product`
container entry point with `ERP4US_SEED_TENANT=ddcae139-c1e8-47d2-8b48-349cb6f30ce5`
and the Automation organization above, plus the operator-provisioned
`MANUFACTURING_MONGODB_URI`. The command requires an existing authored
`NM2-AUT-00002/A` in that scope and adds one priced product with the BOM's
output name and the synthetic `price_eur` string `1290.00` per `EA`. Replaying
the same snapshot succeeds; a conflicting priced snapshot fails without
replacement. The seed does not run at startup. There is no schema migration;
use the normal disposable volume reset to remove seeded data.

`GET /v1/manufacturing/products` reads the existing EUR-only product shape with
`manufacturing.plan.read`. `POST /v1/sales/orders` resolves that exact SKU and
revision and the owner profile of `NM2-AUT-CUSTOMER-002`. Grant the seller
`sales.order.draft.create`, `sales.order.read`, `manufacturing.plan.read` and
`master-data.partner.read` only in Automation. Read back the saved draft through
`GET /v1/sales/orders/{id}`. Three pieces capture `1290.00` EUR per piece and
`3870.00` EUR total. With the BOM present but the priced product missing, the
draft is rejected with HTTP 422. No new HTTP route or permission is needed.

The Backend fixture covers admission and readback with synthetic identity.
Joined Platform OIDC admission, v2 confirmation and Inventory
warehouse/stock/allocation through their owners remain separate. Supplier
catalog references and single-quantity quote drafts do not establish price
lists, tiers, lead times or issued purchase documents. Follow the reference flow under
[#152](https://github.com/erp4us-org/erp4us/issues/152) and
[#16](https://github.com/erp4us-org/erp4us/issues/16), with the planned purchasing
work under [#381](https://github.com/erp4us-org/erp4us/issues/381). The existing
v1 transaction fixture remains available.
