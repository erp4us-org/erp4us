# NovaMotion v2 company catalogs

The Master Data owner provides an opt-in synthetic profile for catalog readers
and partner stewards. It seeds six separate company organizations in the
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
The default is 120 new Articles. To request 10,000, pass
`-e ERP4US_NOVAMOTION_ARTICLES=10000` before the service name and run the
verifier with `--articles 10000`. Supported totals are 6–10,000 new v2
Articles, excluding any v1 rows. The [fixture](../../services/master-data/src/novamotion-companies-v2.json)
is the authority for company names, scope IDs, Article families, and partner
names. It uses descriptive Article names because the owner has no separate
description field. Each company receives one customer, one supplier, and one
registered unit. Goods Articles use existing stock/purchase/sales unit roles
with `EA` and increment `1`. Services uses the registered `H` unit in its catalog
scope; there is no non-stock Article unit binding in the owner. Its service
Articles have no stock-unit roles and need no warehouse or Inventory service.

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
and hashes the returned catalog data. Each reader is denied access with a
neighbor company's scope (`403`); looking up that company's IDs within the
reader's own scope returns `404`. The synthetic issuer is for developer tests.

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

### Platform intake

Use the reviewed Backend source revision for both the owner and its seed
binary. The current [Keycloak preview provisioning](identity.md) binds readers
to the legacy organization; it does not provision v2 memberships or a
six-company selector. Backend authorization already supports separate grants
per verified subject and organization. The smallest compatible Platform change
is opt-in provisioning for real demo-realm subjects with scoped Master Data
read grants and the matching scope choices, using the existing identity policy
format. This seed does not provision identities, organization resources,
cross-tenant grants, or intercompany relationships.

v2 contributes Catalog and Partner data only. It adds no supplier price lists,
BOMs, inventory, receipts, purchasing, Sales orders, production, shipments,
financials, or service transactions. Keep the v1 transaction fixture and the
existing downstream owner proofs for those scenarios where supported.
