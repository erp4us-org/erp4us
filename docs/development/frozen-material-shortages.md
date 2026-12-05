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
- **Expected open purchase supply:** [Procurement's expected-supply read](#check-purchase-evidence-for-a-shortage)
  supplies issued-line and confirmed delivery-date evidence. Remaining
  quantity is explicitly unavailable in the current runtime.

Both live evidence fields on the historical endpoint remain `not_evaluated`.
The new GET uses existing grants and records, with no writes or migration.
Rollback removes the GET and leaves existing reads and data usable.

### Synthetic planner for the combined Platform rehearsal

For [Platform #35](https://github.com/erp4us-org/erp4us-platform/issues/35),
use `material-evidence-planner` (subject and actor
`1d227475-9d43-46db-af55-58a20d8b15ce`) in the disposable loopback realm
`https://127.0.0.1:19443/realms/erp4us-execution`. The principal has one grant:
`inventory.material-plan.read`, `manufacturing.plan.read` and
`inventory.production-readiness.read` in NovaMotion tenant
`ddcae139-c1e8-47d2-8b48-349cb6f30ce5`, organization
`3e793fb5-75a7-45f6-8f66-45a58fcec674`. It has no write or platform permissions.
The tested backend commit is recorded in the PR linked from [#256][planner].

From that backend checkout, prepare a fresh identity directory:

```sh
proof_dir=$(mktemp -d)
ERP4US_PREVIEW_BUDGET_APPROVALS=1 \
ERP4US_PREVIEW_PURCHASE_ISSUANCE=1 \
ERP4US_PREVIEW_RECEIVING=1 \
ERP4US_PREVIEW_MATERIAL_EVIDENCE_PROOF=1 \
  python3 scripts/preview-identity.py prepare-execution "$proof_dir/identity"
```

Mount `"$proof_dir/identity"` through `ERP4US_IDENTITY_DIR` in the
[isolated execution overlay][execution-overlay]. After its Keycloak starts,
run `python3 scripts/preview-identity.py configure-execution "$proof_dir/identity"`.
Use a new Compose project and volumes every time. To remove the planner, tear
down the disposable project and prepare a fresh realm without
`ERP4US_PREVIEW_MATERIAL_EVIDENCE_PROOF=1`. The ordinary preview does not
provision this account even if the option is set.

Seed only synthetic NovaMotion data for warehouse
`49e7372b-0b8d-4363-b610-99ce38348825`. Use the overlay's Inventory build args
`ERP4US_EXECUTION_PROOF_BUILD=1` and `ERP4US_INVENTORY_RECEIVING_PROOF_BUILD=1`
and runtime flags `ERP4US_PREVIEW_EXECUTION=1` and `ERP4US_INVENTORY_RECEIVING_PROOF=1`.
Identity grants have tenant and organization fields, with no warehouse field.
Inventory enforces the exact configured warehouse on the live read. The
historical reads are organization-scoped, so isolation for those reads relies
on the fresh single-warehouse dataset. Do not mount this policy into a shared
runtime or import customer data.

Use the existing synthetic workflow actors to create the order, plan, and
receipt. Give the planner the resulting IDs and open
`/material-shortages?order=<order-id>&line=<line-id>&plan=<plan-id>` in the
pinned UI. This path does not require Sales or reservation grants. The
identity option only provisions the account; it does not set
`currentLeafAllocation`. Keep that UI feature disabled outside the separate
Platform browser proof. The backend fixture can be checked without an identity
provider or database using `python3 tests/integration/preview_receiving_identity.py`.

## Check purchase evidence for a shortage

Call [`getPreviewExpectedPurchaseSupply`][purchase] with the same exact
`plan_id` and `?sku=NM-ENDPLATE`. The buyer or planner needs
`procurement.purchase-order.read` in the same verified tenant and organization.
The query covers that plan's single issued batch and exact SKU; the purchase
record has no warehouse association. A warehouse filter is rejected, and this
read cannot answer whether any other plan or warehouse has ordered plates.
A draft (including a manual one) is not issuance.

The batch ID, issuance time, purchase order and line IDs, and material
revision (including null) identify the source. Lines are sorted by purchase
order and line IDs. Shared assembly paths reuse the same row for the same
issued tuple; different revisions remain distinct. `ordered_pieces` is the
original exact EA quantity. Each date is either `unknown` or the last
confirmed business date, with its recording time and revision. A past date
remains historical evidence and may need reconfirmation; it is not evidence
of arrival. `observed_at` records when this read completed; the underlying
records have separate timestamps and no common receipt watermark.

`outstanding_pieces: null` with `balance_status: unavailable` is the bounded
answer, even with a confirmed date. The per-line receipt projection exists
only in tests, and the Preview issuance model has no cancellation or closure
record. Neither initial order quantities nor absent receipts establish
outstanding supply. An empty `lines` array only means no matching issuance
within that batch; `404` means no visible issued batch and `503` means the
owner could not verify the evidence. The read uses existing grants and data;
rollback removes the route without migration or data changes.

**Next UI integration for [#126][blocker]:** Extend the explanation from the
order and workspace input using the existing authorized Inventory reads.
Query Procurement once per plan and SKU and reuse purchase tuples across
assembly paths. Inventory's current leaf rows represent unrevisioned EA
inputs: attach only purchase lines with `revision: null` and `unit: EA`.
Show issuance and the confirmed or unknown date separately from stock; link
the batch and line and show source timestamps. Keep denial, failed reads, empty issuance and
aged evidence distinct. The synthetic **20 required / 14 held / 6 missing**
does not change. Display “4 expected, not allocated” only once the owner
can establish an open balance of four from committed partial receipts and
verified open status (excluding canceled and closed lines). Until then,
show that the open quantity is unavailable. A service-only order with no
material plan needs no purchase lookup. No purchase action follows from
this explanation.

[plan]: ../../contracts/openapi/inventory-v1.yaml
[bom]: ../../contracts/openapi/manufacturing-v1.yaml
[purchase]: ../../contracts/openapi/procurement-v1.yaml
[blocker]: https://github.com/erp4us-org/erp4us/issues/126
[planner]: https://github.com/erp4us-org/erp4us/issues/256
[execution-overlay]: ../../tests/integration/compose.execution-proof.yaml
