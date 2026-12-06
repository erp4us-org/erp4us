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
record. See the [remaining-quantity prerequisites](#remaining-quantity-prerequisites).
Neither initial order quantities nor absent receipts establish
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

### Remaining-quantity prerequisites

[#257](https://github.com/erp4us-org/erp4us/issues/257) follows the bounded
read in [#255](https://github.com/erp4us-org/erp4us/pull/255). A planner needs
to know how many pieces are still expected on an exact issued line. That
requires evidence from both owners for the same verified tenant, organization,
plan, purchase order and purchase line, with the issued SKU, revision and unit
as consistency checks. Neither owner reads the other's database.

1. **Inventory receipts and completeness.** Inventory owns accepted quantities:
   only committed receipt results count. [#23's approved preview work][receipt-work]
   covers the scoped producer and Procurement observation. Reuse the
   [receipt-posted contract][receipt-event] (protocol and schema `1.0.0`),
   its exact Inventory publisher binding, tenant subject and verified
   organization, and the [Procurement projection proof][receipt-projection].
   Persist inbox and projection changes before ACK. Exact replay leaves the
   original effect unchanged; conflicting identities and known sequence gaps
   cannot advance a usable balance. The
   proposed `getPreviewPurchaseReceiptStatus` is only an observation through
   the last applied sequence. A contiguous prefix does not prove that no
   later receipt is in flight, and `projected_at` and broker lag do not
   establish source freshness. For #257, define a separately authorized
   Inventory read or checkpoint that proves the latest committed position for
   that exact line at a stated observation point, including how a complete
   empty history is attested. Define revision, freshness and recovery rules
   before using it. Until then, absence of receipts is not evidence of zero
   received. This work extends the [receipt observation design][observation].

   [#260](https://github.com/erp4us-org/erp4us/issues/260) adds the proposed
   `getPreviewPurchaseReceiptCheckpoint` to Inventory's opt-in receiving proof.
   The caller needs both existing read grants: Inventory receipt read and
   Procurement receipt-source read, for the same verified actor and scope.
   The read verifies the exact issued line and its immutable Inventory plan row
   before checking the head in a single majority-committed snapshot. Each
   accepted lot advances that head atomically with the receipt, ledger and
   outbox. An absent head attests an empty history only if the row has no
   conflicting binding. `observed_at` records read completion; the checkpoint
   does not exclude subsequent commits or provide a freshness or balance
   guarantee. An outage gives no new checkpoint. Restore Inventory receipt
   heads, receipts, ledger and outbox together before serving again.
   This additive proof route needs no migration or SDK change; rolling it back
   removes the read without changing stored data.
2. **Procurement cancellation and closure.** The
   [issuance design][issuance] leaves cancellations and corrections to later
   work. Define a scoped, revisioned Procurement lifecycle record against the
   immutable issued line under [PUR-001][pur]. Owner review must establish who
   may cancel or close, the meaning of each transition and any canceled
   quantity, and how the outcome is made consistent with a concurrent or
   late Inventory receipt. Require a reviewed cross-owner handoff or
   reconciliation contract for that boundary before enabling the transitions.
   There is no approved rule for these operations in #257. The absence of a
   lifecycle record on an older issued line cannot be treated as proof that
   the line is open.

   [#265](https://github.com/erp4us-org/erp4us/issues/265) adds the Procurement
   exact-line `getPreviewPurchaseLineLifecycle` read for a synthetic local proof.
   Start Procurement's query process with `ERP4US_PROCUREMENT_LINE_LIFECYCLE_PROOF=1`
   to expose the route; it is off by default. It uses the existing scoped
   `procurement.purchase-order.read` entitlement and binds the plan, purchase
   order and line IDs to the immutable batch. The response includes the Sales
   line and pinned material from issuance, with `lifecycle_status: unavailable`
   and `outstanding_pieces: null`. `issuance_observed_at` timestamps that
   read of issuance only. [#267](https://github.com/erp4us-org/erp4us/issues/267)
   adds an optional synthetic closure or cancellation attestation bound to that
   exact tenant, organization, plan, batch, purchase order and line. The
   disposable MongoDB test is the only writer: it stores one immutable fact
   with revision 1, source ID and a validity window. An identical replay
   preserves the first fact; changed content conflicts. A missing, expired
   or not-yet-valid fact is omitted; unreadable or invalid proof data yields
   `503`. No fixtures are loaded at startup and no migration or grants are
   required. Disabling the proof removes the route.

   This revision and window apply only to the fixture. Even with an attestation,
   both operational lifecycle and balance remain unavailable. An Inventory
   checkpoint of 8 committed pieces against 12 issued cannot establish a
   current balance without compatible owner revisions and freshness.
3. **Procurement remaining-quantity read.** Once both prerequisites are
   verified at a compatible evidence point, Procurement can reconcile the
   immutable issuance, accepted receipts and lifecycle evidence. Keep the
   `procurement.purchase-order.read` entitlement and verified scope. Publish
   exact line references, source revisions and freshness for a numeric result
   under a reviewed contract. The existing v1 `ExpectedPurchaseSupply` schema
   permits only `unavailable` and `null` for the balance; introducing numeric
   results requires explicit contract evolution. No inferred delivery date,
   warehouse association or stock allocation follows from this read.

| Synthetic acceptance case | Required evidence or result |
|---|---|
| 12 ordered, 8 accepted, line verified open | With complete, compatible evidence, 4 EA outstanding. The existing receipt-observation contract can represent 8 received / 4 open through sequence 1, but that alone still leaves expected supply unavailable. |
| Exact replay or duplicate receipt | The accepted total is still 8. Conflicting reuse of a receipt identity or sequence must not produce an outstanding quantity. |
| Verified canceled or closed line | Exclude it from expected open supply after applying the approved lifecycle and receipt reconciliation rules; retain the original issuance and accepted receipts as separate facts. |
| Missing sequence, unseen tail without an owner checkpoint, or stale or incompatible evidence | Unavailable, even when the response was just generated or the last observed receipt was recent. |
| Foreign tenant, organization, or mismatched issued tuple | Outside the caller's authority or visible scope; no quantity is disclosed and unrelated evidence cannot affect the selected line. |
| Receipt or lifecycle source unavailable | Unavailable, not zero. Preserve visible issuance and confirmed dates when they are independently verifiable. |

These are synthetic acceptance cases for the separated work. The current API
does not implement a reconciled balance or change Inventory's held or missing
quantities.

[plan]: ../../contracts/openapi/inventory-v1.yaml
[bom]: ../../contracts/openapi/manufacturing-v1.yaml
[purchase]: ../../contracts/openapi/procurement-v1.yaml
[blocker]: https://github.com/erp4us-org/erp4us/issues/126
[planner]: https://github.com/erp4us-org/erp4us/issues/256
[execution-overlay]: ../../tests/integration/compose.execution-proof.yaml
[receipt-work]: https://github.com/erp4us-org/erp4us/issues/23#issuecomment-7326774144
[receipt-event]: ../specifications/nats-messaging.md#proposed-inventory-purchase-receipt-posted-v1
[receipt-projection]: ../../services/procurement/src/receipt_projection.rs
[observation]: ../rfc/preview-purchase-issuance.md#procurement-observes-committed-receipts
[issuance]: ../rfc/preview-purchase-issuance.md#procurement-owns-issuance
[pur]: ../requirements/catalog/PUR.yaml
