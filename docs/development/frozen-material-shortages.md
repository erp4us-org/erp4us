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

## Owner evidence still needed for a live explanation

- **Current actual allocation:** Inventory's [`getPreviewRunStockReadiness`][plan]
  observes direct inputs for one eligible pending run in the execution proof.
  [`getPreviewPurchaseReceiptAllocation`][plan] requires a known purchase pair
  already bound by a receipt. Neither provides a plan-wide observation covering
  shared leaves, receipts, released/consumed holds and posted runs together.
  The missing Inventory contract is a scoped, exact-plan read of current net
  leaf demand and eligible allocated quantities, including observation time and
  explicit unavailable states for unresolved rows. A six-piece receipt only
  supports 14 held and 6 missing when receipt allocation and current owner
  state support it. The historical endpoint continues to report 8 held and
  12 uncovered after the receipt.
- **Expected open purchase supply:** Procurement's
  [`getPreviewPurchaseReceiptSource`][purchase] is an immutable issuance source
  for receivers. [`getPreviewPurchaseReceiptStatus`][purchase] is a proposed
  per-line receipt projection. The missing Procurement contract is an
  authorized, plan-scoped open-supply read keyed by the exact material and
  issued purchase line, with balance freshness and uncertainty. Open supply
  is never added to Inventory holds.

Both live evidence fields return `not_evaluated` on this historical endpoint.
This additive endpoint has no migration; rollback removes the GET and leaves
existing material-plan reads and data usable.

[plan]: ../../contracts/openapi/inventory-v1.yaml
[bom]: ../../contracts/openapi/manufacturing-v1.yaml
[purchase]: ../../contracts/openapi/procurement-v1.yaml
