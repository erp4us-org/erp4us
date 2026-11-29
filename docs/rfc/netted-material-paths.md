# Material shortage paths in a pinned plan

**Proof, not a public path contract.** See [#126](https://github.com/erp4us-org/erp4us/issues/126) and the [current allocation proposal](https://github.com/erp4us-org/erp4us/blob/7222f0e/docs/rfc/inventory-material-allocation.md). The Inventory allocation proof stores a versioned trace only on newly created proof plans. It does not grant access or change either owner's read API.

## What can be shown

- Manufacturing owns the pinned product revision and structure. Inventory records which leaf occurrences were initially short while executing the actual netting traversal. `leafShortagePathsV1` stores 1-based child positions in the same document's immutable `structure`, grouped by leaf SKU. It records no extra demand, holds, or path-level quantities. Absence on a legacy plan is not evidence of no affected path.
- An occurrence underneath an already covered assembly is a gross relationship, not a net shortage. A leaf occurrence fully held during initial netting is also excluded. Repeated paths to one SKU reference one allocation row and must not duplicate its counts.
- Later receipts allocate to the row, not a specific path. If a current shortage remains and the initial trace has one occurrence, it identifies the affected path for the supported receipt-only lifecycle. If several occurrences were initially short, some may have been covered by later receipts; present them as contributing paths without claiming which still lack stock. A now-covered row is not a current blocker. Releases, consumption or reassignment would require separate owner evidence; this trace is not a policy for redistributing holds.

The separate [Preview run-readiness proof](https://github.com/erp4us-org/erp4us/commit/f8313c5) asks whether one pinned run has its own direct inputs. It deliberately rejects shared ownership. This trace describes order-line leaf shortages and can reference shared paths, but cannot authorize a run or supply its per-run quantities.

## Before exposing paths

Review a separate, bounded contract that relates exact plan/revision references to authorized Manufacturing evidence. Do not advertise the allocation role as a Manufacturing grant or return internal BSON to browsers. The owner read must reject mismatched or unavailable evidence; Inventory may still show an independently authorized quantity without attributing a path. The direct order route and workspace input must use the same authorized facts and provide an equivalent keyboard-accessible text path. A service-only order must not require either a BOM or a warehouse.

The smallest proof checks that tracing and ordinary netting produce identical allocations; gross-only and already-held occurrences are excluded; a shared SKU has one shortage and several reference positions; and receipt posting does not rewrite either the plan or its trace. This does not prove an integrated Manufacturing read or a live Workspace answer.
