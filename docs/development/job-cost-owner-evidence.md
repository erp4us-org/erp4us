# Job forecast: authorized owner evidence proof

[Issue #339](https://github.com/erp4us-org/erp4us/issues/339) is a repo-local,
read-only proof for a controller who needs to know which costs are supported
for one build. The NovaMotion example shows that Procurement issued **12 EA
at a gross line value of EUR 361.20** for the selected end-plate line.
The controller still cannot answer “What will this job cost at completion?”
from that fact alone.

## What owners can supply today

| Forecast input | Current owner contract and authorization | What it establishes / what is missing |
|---|---|---|
| Issued job or approved baseline | Manufacturing v1 `GET …/production-runs/{sku}/{revision}/release` under `manufacturing.production-run.read`; Inventory v1 frozen material plan and shortages under `inventory.material-plan.read` | Immutable production instructions pinned to run, plan and Sales line; planned material quantities. Neither owner publishes an approved monetary baseline, cost revision, comparable plan-to-date or job budget policy. |
| Measured work | Manufacturing v1 `GET …/production-runs/{sku}/{revision}/completion` under `manufacturing.production-run.read`; Inventory v1 posting and receipt evidence under its own inventory grants | Exact accepted run measurements with completion/run IDs and recording time, and separate stock effects. Pieces accepted, produced, consumed or received do not establish recognized job money, approved labor effort or an effective financial cutoff. |
| Committed purchase | Procurement v1 `getPreviewPurchaseOrderBatch` under `procurement.purchase-order.read`; separate line lifecycle, receipt and delivery reads | Exact, durable **local issuance** tied to a plan and original Sales line, approved terms/policy revisions and immutable EUR line values. Draft terms and approval alone do not issue. Local issuance does not prove supplier transmission or acceptance. Receipt quantities and lifecycle reads do not certify a financial open balance. |
| Rate or quote | Master Data v1 `previewSupplierCatalogPrices` under `master-data.supplier-catalog.read`; Procurement v1 manual-draft quote reference and plan terms | Preview proposes a price and resolves an article; a quote reference is inert. Approved purchase terms support only the issued purchase value. No compatible approved date-effective quote, labor rate, FX or remaining-work cost snapshot was found. Commercial prices are not job cost rates. |

Sources: [Manufacturing v1](../../contracts/openapi/manufacturing-v1.yaml),
[Inventory v1](../../contracts/openapi/inventory-v1.yaml),
[Procurement v1](../../contracts/openapi/procurement-v1.yaml),
[Procurement v2](../../contracts/openapi/procurement-v2.yaml),
[Master Data v1](../../contracts/openapi/master-data-v1.yaml) and
[Sales v1](../../contracts/openapi/sales-v1.yaml).

## Implemented boundary

- The caller pins a tenant and organization, plan and proposal, the original
  Sales order and line, batch, purchase order and line, terms revision, policy
  ID and revision, SKU and item revision (including null). The Sales pair is
  build attribution in this proof; it grants no access and is not a general
  job or project ID. There is no search by SKU, supplier or “latest”.
- The adapter makes one `GET /v1/procurement/proposals/by-plan/{plan_id}/purchase-orders`
  on the disposable loopback owner. It forwards the original bearer and the
  scope selectors. Procurement verifies identity, the existing read grant and
  both scope components before looking up the batch. The current route reads
  the authorized batch even though the proof only returns one pinned line.
  The response does not echo scope; the proof relies on the scoped owner read
  and independently checks the returned IDs and revisions. It does not expose
  the raw batch, unrelated lines, or raw owner errors.
- The inclusive UTC `as_of` cutoff admits only `issued_at <= as_of`. The
  model's UTC `known_at` is this read's observation time after the HTTP reply.
  The owner stamps `issued_at` before its transaction commits; the stamp
  cannot establish historical availability. This proof accepts no historical
  knowledge cutoff. Re-reading the immutable line with the same pins and
  `as_of` reproduces the evidence when authorized; a new observation advances
  `known_at`. A replay always reauthorizes; it does not use a cache.
- V1 supports EUR only. The adapter parses canonical minor units and checks
  that the selected whole-EA line total agrees with quantity times its
  persisted unit price. It returns the owner's exact gross value, without
  conversion or rounding. 401/403 yield denial, 404 or a missing exact child
  yields missing, and mismatched pins, incompatible currency, an issuance
  after cutoff or invalid evidence yield explicit unknown reasons. A single
  attempt has an eight-second transfer deadline and a 128 KiB body limit
  (curl 8.4+); transport/owner failures leave the evidence unavailable.

The [owner proof](../../tests/contracts/cost_forecast/owner_assembly.py) uses the
[deterministic forecast model](synthetic-job-cost-forecast.md)'s currency
and cutoff values. `IssuedLineEvidence` does not become a `SyntheticSnapshot`
or a complete job commitment set. Baseline, comparable plan, recognized
actuals, open commitments, rate/quote evidence and uncommitted remaining
estimates are explicitly unresolved, so remaining cost, completion cost and
both variances remain unknown. The existing synthetic build and service-only
fixtures still exercise the deterministic calculation in isolation. For a
service-only job with no Procurement plan, this adapter cannot establish even
one commitment; absence of this evidence cannot assert a zero balance.

## Run and interpret the proof

The normal Compose CI NovaMotion step opts in on a disposable, freshly seeded
stack. On the same [local synthetic setup](novamotion-order-scenario.md),
run the scenario twice before changing opening stock:

```sh
ERP4US_TEST_COST_FORECAST=1 PYTHONPATH=tests/contracts/cost_forecast \
  python3 tests/integration/novamotion_scenario.py
```

The proof checks the genuine Procurement read, missing and stale pins,
currency and cutoff mismatches, missing/expired authentication, wrong grants,
wrong tenant and organization (including an authorized but empty scope),
and repeated reads. `./scripts/quality/check.sh --contracts` also exercises
ambiguous or malformed responses, timeout/outage, and the unchanged
synthetic-only calculation. The switch is off by default and only affects the
test runner. There is no contract, grant, datastore, deployment or posting
change. Removing the test opt-in restores the prior scenario execution.

For any later forecast that can produce totals, owners still need to publish
authorized, job-attributed and versioned cost baselines, recognized costs
linked to commitment lines, complete remaining estimates with applicable
rates/quotes, and evidence of completeness through both cutoffs. The proof
adds candidate backend evidence for [#129](https://github.com/erp4us-org/erp4us/issues/129)
and [#128](https://github.com/erp4us-org/erp4us/issues/128) under the
[#189](https://github.com/erp4us-org/erp4us/issues/189),
[#191](https://github.com/erp4us-org/erp4us/issues/191) and
[#192](https://github.com/erp4us-org/erp4us/issues/192) direction.
[SDK #84](https://github.com/erp4us-org/erp4us-sdk/pull/84) and
[UI #106](https://github.com/erp4us-org/erp4us-ui/pull/106) still consume the
separate fixture-only proof.
