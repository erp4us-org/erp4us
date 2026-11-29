# Material shortage paths in a pinned plan

**Opt-in proof, not a public path contract.** See [#126](https://github.com/erp4us-org/erp4us/issues/126) and the [current allocation and drill-down proposal](https://github.com/erp4us-org/erp4us/blob/e6cbbd1/docs/rfc/inventory-material-allocation.md). Inventory stores a versioned trace only on newly created proof plans. The standard builds, deployed grants and Preview stack do not expose it.

## What can be shown

- Manufacturing owns the pinned product revision and structure. Inventory records which leaf occurrences were initially short while executing the actual netting traversal. `leafShortagePathsV1` stores 1-based child positions in the same document's immutable `structure`, grouped by leaf SKU. Internal initial deficits reconcile the complete trace with the historical leaf shortage; they are not returned or used to assign current holds. Absence on a legacy plan is not evidence of no affected path.
- An occurrence underneath an already covered assembly is a gross relationship, not a net shortage. A leaf occurrence fully held during initial netting is also excluded. Repeated paths to one SKU reference one allocation row and must not duplicate its counts.
- Later receipts allocate to the row, not a specific path. If a current shortage remains and the initial trace has one occurrence, it identifies the affected path for the supported receipt-only lifecycle. If several occurrences were initially short, some may have been covered by later receipts; present them as contributing paths without claiming which still lack stock. A now-covered row is not a current blocker. Releases, consumption or reassignment would require separate owner evidence; this trace is not a policy for redistributing holds.

The separate [Preview run-readiness proof](https://github.com/erp4us-org/erp4us/commit/f8313c5) asks whether one pinned run has its own direct inputs. It deliberately rejects shared ownership. This trace describes order-line leaf shortages and can reference shared paths, but cannot authorize a run or supply its per-run quantities.

## Proof read and activation gate

The proof route matches the caller's allocation revision before requesting the exact pinned Manufacturing tree with the same authorized caller and scope. It requires equality with the normalized frozen tree and a trace that reconciles with the initial leaf shortage. It never advertises the allocation role as a Manufacturing grant or returns the internal BSON or positions. If Manufacturing is denied, unavailable or mismatched, Inventory may still show an independently authorized quantity without attributing a path.

Before activation, review the bounded contract and the integrated deployment's role and restore policy. The direct order route and workspace input must use the same authorized facts and provide an equivalent keyboard-accessible text path. A service-only order must not require either a BOM or a warehouse. The proof is not a live Workspace answer or approval of a production run.
