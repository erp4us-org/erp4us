# NovaMotion v1: Atlas order, material shortage and supplier delay

[Issue #309](https://github.com/erp4us-org/erp4us/issues/309) extends the
[optional Article catalog](first-working-erp.md#browse-the-optional-novamotion-article-catalog)
with one synthetic order for a planner and buyer. The
[versioned inputs](../../tests/integration/fixtures/novamotion/v1/scenario.json)
reference the existing NovaMotion customer, released BOM, supplier, opening stock
and synthetic budget policy. There are no additional partner, BOM or stock fixtures.

## Run and reset

Use the HTTP integration fixture on an isolated local Docker daemon with unused
loopback ports. Use a fresh project name and volumes; never use the browser
preview, a shared stack, a real identity policy or imported data. The seed uses
the existing synthetic test identities, including separate preparer, department
approver, budget approver, issuer and confirmation buyer. It is not part of
normal service or demo startup and does not change any default grants.

From a clean checkout of this repository:

```sh
export COMPOSE_PROJECT_NAME=novamotion-v1-local # use the assigned name on a test runner
export COMPOSE_FILE=compose.yaml:compose.delivery.yaml:compose.manufacturing.yaml:compose.sales.yaml:compose.sales-events.yaml:compose.inventory.yaml:compose.procurement.yaml:compose.procurement-approvals.yaml
export ERP4US_PROCUREMENT_BUDGET_POLICY_FILE=./contracts/examples/procurement/budget-policy-v1.json
sh scripts/init-dev.sh
python3 tests/integration/identity_fixture.py
docker compose up --build -d master-data manufacturing sales sales-relay inventory inventory-worker inventory-plan-relay procurement procurement-worker
docker compose run --rm -T manufacturing-seed
docker compose run --rm -T master-data-seed
docker compose run --rm -T master-data-catalog-seed
docker compose run --rm -T inventory-seed
python3 tests/integration/novamotion_scenario.py
```

The script imports mappings, confirms the Sales order, reserves materials, sends
the shortages through JetStream, saves and approves terms, issues one local
purchase order, then explicitly applies one synthetic supplier confirmation.
It reads the resulting owner state and prints the IDs to use for follow-up
reads. No supplier is contacted. The CSV preview is a separate read.
The same rehearsal seeds the [exact Article classification example](article-classification.md#find-catalog-articles-by-exact-classification)
in Master Data and reports its pinned class and Article IDs.

On the same untouched dataset, rerun the Python command to resume an interrupted
seed or verify replay. The order and client command IDs are deterministic. Owners
allocate their own line, plan, event and purchasing IDs; these stay stable on
replay, but may differ on a new stack. Conflicts or unexpected owner evidence fail
the run. Retry does not replenish stock or undo subsequent edits. To recreate
opening conditions, run `docker compose down --volumes` with the same files and
**disposable** project name, then repeat from `docker compose up`. Keep the
generated test environment for reuse; it is local and private. To omit the
scenario, leave the Python command out of the next fresh start.

## Questions to try

| Question | Expected evidence |
|---|---|
| What did Atlas order? | Sales `GET /v1/sales/orders/{order_id}`: one confirmed line for 10 EA of `NM-1000/A`, EUR 2,490.00 each, EUR 24,900.00 total. Inventory's [reservation][inventory] reports 0 finished units held, 10 outstanding. |
| Why can't I build it? | Inventory's [frozen shortage explanation][shortages] identifies the pinned path `NM-1000/A → NM-1100/A → NM-ENDPLATE`: 20 required, 8 held and 12 missing at netting time. The other uncovered parts are 6 motors, 10 spindles, 8 rails and 10 sensors. The frozen result does not evaluate current allocation. |
| What did we buy, and what is late? | [Procurement][purchasing] links the same plan to one locally issued Vectordrive order with those five EA lines, EUR 1,882.40 total. The end-plate line's v2 confirmation read records the buyer's original 12 March 2027 request and the supplier's 17 March 2027 confirmation: a five-day variance and a material supply risk. It does not establish a missed customer commitment. |
| Did that confirmation cover the shortage? | The [expected-supply read][supply] shows 12 EA originally ordered on the end-plate line and the confirmed date. Open quantity is unavailable. Neither issued nor confirmed supply is receipt or allocation evidence; the frozen plan is unchanged. |
| What if the supplier sends a new price list? | With the existing catalogue read grant in NovaMotion, preview the [Vectordrive CSV](../../tests/integration/fixtures/novamotion/v1/vectordrive-price-preview.csv) against the seeded supplier. `VD-ENDPLATE` maps to the end-plate Article with `currentPriceUnknown`; `VD-UNLISTED` has no mapping. The EUR 30.10 purchase term is from this transaction and is not an authoritative old catalogue price. The EUR 32.50 proposal does not change terms, issuance, or stock. |

There are no receipts, production postings, shipments, customer delivery promises
or reconciled open PO balances in this seed. The isolated [execution proof](first-working-erp.md#run-the-isolated-production-and-dispatch-proof)
exercises later stages separately. Job costing ([#129][cost]) and shared capacity
([#127][capacity]) remain outside this scenario. The opt-in
[owner evidence proof](job-cost-owner-evidence.md) reads one gross issued
line; the [synthetic completion forecast fixture](synthetic-job-cost-forecast.md)
exercises the separate calculation.
The existing `SVC-COMMISSION`
Article is a counterexample: its presence does not imply a BOM, shortage or
warehouse workflow.

The scenario checks the real owner HTTP responses, foreign organization and tenant
isolation, and price preview denial with insufficient grants. It uses the same
fixtures and endpoints as the existing catalog, material-plan, issuance and
supplier-confirmation suites. It does not complete [#152][demo] or qualify a
released or deployed demo.

[inventory]: ../../contracts/openapi/inventory-v1.yaml
[shortages]: frozen-material-shortages.md
[purchasing]: ../../contracts/openapi/procurement-v1.yaml
[supply]: frozen-material-shortages.md#check-purchase-evidence-for-a-shortage
[cost]: https://github.com/erp4us-org/erp4us/issues/129
[capacity]: https://github.com/erp4us-org/erp4us/issues/127
[demo]: https://github.com/erp4us-org/erp4us/issues/152
