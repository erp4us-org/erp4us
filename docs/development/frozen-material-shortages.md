# Explain a pinned material shortage

A planner with `inventory.material-plan.read` and `manufacturing.plan.read` can
open a Sales order line's [Inventory material plan][plan]. Use its `id` as
`plan_id` in [the shortage read][plan]. The owner verifies both grants in the
selected tenant and organization and reads the one committed plan. The
Manufacturing structure used here is the normalized tree saved with the plan
when Inventory originally called [Manufacturing's gross requirements preview][bom].

In the synthetic NovaMotion order for ten `NM-1000/A`, the first row is
`NM-ENDPLATE`: 20 EA requested, 8 EA reserved, 12 EA uncovered **at netting
time**, through `NM-1000/A → NM-1100/A`. Rows are ordered by SKU, not by supplier
dates or criticality. Shared demand has one total per material. The paths show
the branches that ran short in the original netting order; a path never
implies a separate copy of the total. Stocked assemblies suppress their
covered child demand. If the stored tree is absent, `parent_paths` is null;
if tree and rows disagree, Inventory returns 503.

The plan ID, creation time, product revision, and Sales confirmation event
identify the historical evidence. A different selected plan ID returns 409.
A missing plan (including a service-only order line) returns 404; an empty
shortage list establishes only that the plan had no uncovered leaf material
at netting time.

## Observe current allocation before production posts

In the opted-in Inventory execution preview, a planner with
`inventory.material-plan.read` and `inventory.production-readiness.read` can
take the plan ID from `getMaterialPlan` and use it with the same line in
[`getPreviewCurrentLeafAllocation`][plan]. Inventory checks the live grants
and the configured execution tenant, organization and warehouse. The
historical shortage paths still require `manufacturing.plan.read`. A
service-only line without a plan returns 404; a different selected plan ID
returns 409. The response identifies the exact plan and product revision and
timestamps the MongoDB snapshot used for the observation.

While the exact reservation is still waiting, Inventory verifies the pinned
structure, plan holds, committed receipt allocations and tracked physical
balances in the same snapshot. It reports one row per net leaf, even when
multiple assemblies share that leaf or the leaf is fully held. For the
synthetic order, a confirmed and allocated six-piece end plate receipt changes
the live row to 20 required, 14 held and 6 missing. Preparing or replaying that
receipt does not increase allocation. The historical row stays 20 requested,
8 reserved and 12 uncovered.

An unlinked, released or otherwise non-waiting reservation reports
`not_waiting`; a plan without its stored structure reports `missing_structure`.
A posted run or consumption claim reports `execution_started`. These states
return no leaf quantities. Missing physical balance evidence, disagreement
among owner records, or an unavailable snapshot returns 503. A snapshot can
age; an empty list or a row with zero missing pieces does not establish build
readiness or authorize work.

### Remaining owner evidence

- **After production posts:** Inventory has run postings, stock movements and
  child-hold consumption claims. A receipt allocation row still carries its
  cumulative held total after consumption. There is no plan-wide owner
  projection of remaining net leaf demand and still-eligible holds reconciled
  to exact run consumption and release. The service cannot use original holds
  to fill that gap. [`getPreviewRunStockReadiness`][plan] still answers only for
  a supported pending run's direct inputs.
- **Expected open purchase supply:** Procurement still needs an authorized,
  plan-scoped open-supply read keyed by exact material and issued purchase line,
  with balance freshness and uncertainty. Its existing
  [`getPreviewPurchaseReceiptSource`][purchase] is an immutable issuance source,
  and [`getPreviewPurchaseReceiptStatus`][purchase] is a proposed per-line
  receipt projection. Expected supply is never added to Inventory holds.

Both live evidence fields on the historical endpoint remain `not_evaluated`.
The new GET uses existing grants and records, with no writes or migration.
Rollback removes the GET and leaves existing reads and data usable.

[plan]: ../../contracts/openapi/inventory-v1.yaml
[bom]: ../../contracts/openapi/manufacturing-v1.yaml
[purchase]: ../../contracts/openapi/procurement-v1.yaml
