# Inventory warehouse layout and stock

Refs #526, #528, #530, #573, #575, #445, #24, #322, #345. An inventory steward can configure a
warehouse and move verified free stock between bins or warehouses.
A stock viewer can distinguish located stock from the unlocated pool and
trace posted quantities to their business references. A service-only
company can leave the catalog empty.
The [Inventory OpenAPI contract](../../contracts/openapi/inventory-v1.yaml)
provides the operation IDs and wire schemas for UI and SDK clients.

Run `inventory provision-warehouse` against the Inventory replica set before
using this API, and re-run it when upgrading from the placement-only
version. It is repeatable and creates scoped indexes in `warehouse_layouts`,
`balances` and `stock_movements`. The Inventory `serve` role exposes the
routes outside the dedicated Automation proof. Existing documents are not
backfilled and no location is inferred from old stock.

All paths below are relative to `/v1/inventory`. Send a bearer token and
`X-Erp4us-Tenant` / `X-Erp4us-Organization`. The verified grant in that scope
must include `inventory.warehouse.read` for layout reads or
`inventory.warehouse.write` for layout writes. The HTTP JSON names are
snake_case.

| Method and path | Request | Success |
|---|---|---|
| `GET /warehouses` | Browse parameters | `200` with `rows` and `next_after` |
| `POST /warehouses` | `code`, `name`, optional `adopt_warehouse_id` | `201` warehouse |
| `GET /warehouses/{warehouse_id}` | — | `200` warehouse |
| `PUT /warehouses/{warehouse_id}` | `expected_revision`, `name`, `active` | `200` warehouse |
| `GET /warehouses/{warehouse_id}/locations` | Browse parameters | `200` with `warehouse_revision`, `rows`, `next_after` |
| `POST /warehouses/{warehouse_id}/locations` | `expected_revision`, `code`, `name`, optional `parent_id` | `201` location with `warehouse_revision` |
| `GET /warehouses/{warehouse_id}/locations/{location_id}` | — | `200` location with `warehouse_revision` |
| `PUT /warehouses/{warehouse_id}/locations/{location_id}` | `expected_revision`, `name`, `active`, optional `parent_id` | `200` location with `warehouse_revision` |

A warehouse returns `id`, `code`, `name`, `active`, `revision`, and
`linked_existing`. A location returns `id`, `code`, `name`, `parent_id`
(nullable), and `active`. Location IDs and warehouse IDs are UUIDs; codes
are immutable and unique per organization (warehouses) or per warehouse
(locations), including inactive records. Codes match
`^[A-Z0-9][A-Z0-9_-]{0,31}$`; names are 1–120 Unicode characters, with no
control characters or leading/trailing whitespace. New layouts begin active
at revision `1` with an active root location `GENERAL` named `General`.
Adopt an existing warehouse by passing its scoped stock/runtime UUID; it
keeps that UUID and its existing stock stays where the ledger says it is.

Browse includes inactive rows and sorts by ascending ASCII code. `prefix`
matches the beginning of the code; pass the returned `next_after` as `after`
with the same prefix to continue. `limit` is 1–50 (default 50).
`next_after: null` marks the end. Use IDs in links and writes. The location
list can span pages; re-read if `warehouse_revision` changes mid-browse.
Use `parent_id: null` or omit it to place a node at the root. A parent must be
in the same warehouse, and the graph cannot contain a cycle. Active nodes
require active ancestors. Each warehouse supports at most 256 locations.

Use the latest warehouse revision for **all** layout edits, including
creating or editing a location. Re-read after `409 Conflict` and let the
user confirm a new edit; do not silently repeat a stale edit. `409` also
means a duplicate code, the location cap, or an unsafe deactivation. A
location with active children or nonempty stock cannot be deactivated. A
warehouse with active locations, existing stock evidence, or links to the
legacy runtime cannot be deactivated in this version. Records can be
reactivated when their ancestors are active. Historical IDs are retained.

`400` means invalid input or parent, `401` missing/invalid identity, `403`
missing scoped grant, `404` no such reference in that scope, and `503`
unavailable storage (including missing provisioned indexes). Request body
limits and JSON content type follow the Inventory HTTP adapter (`413` and
`415`). On uncertain layout write outcomes, re-read by ID or code before
submitting another write. Responses are `Cache-Control: no-store`.

## Read and place stock

| Method and path | Grant | Request and success |
|---|---|---|
| `GET /warehouses/{warehouse_id}/stock` | `inventory.warehouse-stock.read` | Query: `sku`, optional `revision` and `location_id`. `200` with the selected item, `unit: "EA"`, `total`, and `buckets`. |
| `POST /warehouses/{warehouse_id}/stock-placements` | `inventory.warehouse-stock.place` | JSON: `movement_id`, `location_id`, `expected_revision`, `sku`, optional `revision`, `direction`, `quantity`. `201` first commit or `200` identical replay; both return `{"movement_id": "<uuid>"}`. |

Select one exact catalog SKU and revision; omission of `revision` selects
the unrevisioned identity. The stock endpoint can read an unconfigured
warehouse by UUID if the scoped item balance exists. For configured
warehouses the response includes all observed buckets for that item. An
explicit `location_id` reads only that location, without descendants. Each
bucket reports `physical`, `reserved` and `available` as whole-EA integer
strings. `location_id: null` in a bucket means **unlocated warehouse pool**.
If the legacy balance does not track physical quantity, both `physical` and
`reserved` are `null`; keep the recorded `available`. When no balance exists
for a configured selection, `total` is `null` and `buckets` is empty.
Display “no balance evidence” separately from an observed `"0"`.
Quantities exclude expected receipts.

An operator can put away verified free stock (`direction: "put_away"`),
or move it back to the original unlocated pool (`"return_to_pool"`).
For example, 10 EA physical and 4 EA held gives 6 EA free in the pool.
After putting 3 EA in `BIN-1`, the pool has 7 physical, 4 held, and 3 free;
`BIN-1` has 3 physical and 3 free. The warehouse totals remain 10 physical,
4 held and 6 free. For the allocation pool, display only the `available`
quantity of the bucket with `location_id: null`, if present. For located
free stock use the non-null location buckets. `total.available` already
includes both; never add a bucket to the total or show the total as
allocatable. Label the pool explicitly: existing reservation,
planning, receipt, production, dispatch and threshold contracts operate on
their original warehouse-pool balances. Stock at a location is eligible
for an explicit located reservation; it becomes eligible for legacy
allocation only after free stock is returned to the pool. The `GENERAL`
location starts without any stock.

Use the reviewed layout revision and a new UUID for each intentional posting.
`quantity` is a canonical whole-EA string from `"1"` through `"1000000"`.
Keep the original request and UUID for uncertain `503` results. Exact replay
requires the original verified actor and scope and returns the same
acknowledgment even after layout edits. A changed intent under the same UUID,
stale revision, inactive layout/location, missing physical evidence or
insufficient free stock returns `409`. No write grants can be inferred from
a successful query. Refresh stock after posting; the result acknowledges the
movement and is not a current stock snapshot.

## Transfer, correct and review movements

| Method and path | Grant | Request and success |
|---|---|---|
| `GET /warehouses/{warehouse_id}/stock-movements` | `inventory.warehouse-stock.journal.read` | Optional `limit` (1–50, default 50) and `after`. `200` with `rows` and `next_after`. |
| `POST /warehouses/{warehouse_id}/stock-transfers` | `inventory.warehouse-stock.transfer` | `movement_id`, `source_location_id`, `destination_location_id`, `expected_revision`, `sku`, optional `revision`, `quantity`, `business_reference`, optional `unit: "EA"`. Add `destination_warehouse_id` and `destination_expected_revision` together to move stock into a location of another warehouse; optionally include a posting `reason`. |
| `GET /warehouses/{warehouse_id}/stock-transfers/{transfer_id}` | `inventory.warehouse-stock.journal.read` | `200` with the immutable inter-warehouse posting from either participating warehouse; `404` for an unknown UUID or a transfer within one warehouse. |
| `POST /warehouses/{warehouse_id}/stock-transfers/{transfer_id}/reversals` | `inventory.warehouse-stock.reverse` | A new `movement_id`, the current `expected_revision`, and `reason`. |

For example, after putting 3 EA of `BOOK-1` into `BIN-1`, a steward can
transfer 2 EA of that same item to `BIN-2`, referencing relocation ticket
`MOVE-14`. The two bin quantities become 1 and 2, the legacy pool stays at
3 free with 4 held, and the warehouse still has 10 physical. To correct
the wrong bin, select the original transfer from the journal, confirm the
full reverse quantity and record a reason. The owner reverses the endpoints
and posts a new row linked by `references.reverses`. A full reversal is
allowed only once and can fail if the destination stock has since moved
or either location is inactive. The original remains readable.

### Transfer between warehouses

Use the location and stock reads to select two distinct warehouses, the
exact bins, and one SKU and revision. Both layouts and both bins must be
active, `expected_revision` and `destination_expected_revision` must
match, and both warehouses must be in the verified tenant and organization.
Send `unit: "EA"` explicitly in new clients; older requests default to EA.
Record a `business_reference` and, when needed, a separate `reason`.
The post acknowledges the movement with `201` or `200` on identical replay.
The same UUID is reserved in both warehouses, and a changed actor, reason or
other intent returns `409`. On `503`, retry the identical command.

Example: `NORTH/A-01` has 20 EA of `BOLT-8` revision `A`, including 5
reserved; `SOUTH/DOCK` has 3 EA. Transfer 7 EA. North has 13 physical,
5 reserved and 8 available; South has 10 physical and 10 available.
The total remains 23 physical, 5 reserved and 18 available. The pools,
ownership, valuation and commitments are unaffected. Inventory takes both
warehouse write fences in a fixed order and commits both bin balances,
their stock revisions and the linked ledger rows in one MongoDB transaction.
Every outstanding count on those positions becomes stale, even if a later
transfer restores the original quantities.

The source journal shows `location-transfer` with `warehouse_delta: "-7"`,
and the destination shows `location-transfer-receipt` with `"7"`. Follow
either row's `references.movement_id` from that warehouse to the detail API.
Both references return the same endpoints, reviewed layout revisions, item,
quantity, actor, recording time, reason, and before/after reconciliation.
A null destination `before` means that no balance existed at posting.
Historical rows written without snapshots return `reconciliation: null`;
current quantities come from the stock read. The reversal endpoint remains
for same-warehouse transfers. A physical return between warehouses is a
separate intentional transfer with a new UUID and audit reference, subject
to the current layout and free stock; it does not mark the original reversed.

## Review stock across the scope

`GET /v1/inventory/stock` (grant `inventory.warehouse-stock.directory.read`)
lists whole-EA buckets of every warehouse in the verified scope, one row per
warehouse, location and item, in one committed snapshot. Rows already contain
warehouse and location codes, names and the root-to-leaf location path, so a
page needs no extra request. Filters: `sku` or `sku_prefix`, `revision` (with
`sku`), `warehouse_id`, `location_id` (direct only), `placement`
(`located` or `pool`) and `include_empty`; sort by `article` (default),
`physical` or `available` with `order`. Page with `limit` (1–50) and the
opaque `next_after`, which is bound to the same sort and order. Emptied
buckets stay hidden unless `include_empty=true`. A null `physical` or
`reserved` on pool stock means no physical count was ever recorded.

Use the location list and the exact stock query to review the two bins and
the applicable layout revisions before enabling an explicit transfer submission.
Use a stable command UUID, retained with its exact request, for an uncertain
outcome. `201` means newly posted and `200` means replay; both return
`{"movement_id": "<uuid>"}`. A UUID is scoped to the warehouse, tenant and
organization, and can represent only one placement, transfer or reversal
there. The same verified actor and intent are required on retry. On `409`,
re-read evidence before showing a new intent for confirmation. A read grant
does not authorize a transfer or reversal. Refresh the stock and journal
after a successful command.

Render the journal newest first and pass `next_after` unchanged for the
next page, until null. Keep the scope and warehouse fixed while paging.
`next_after` is opaque; refresh from the first page after new postings.
Show the recorded time, actor, item, unit, endpoints and available
references. For historical receipts, production, dispatch and preview
openings, the quantity is the signed ledger delta. For a placement,
transfer or reversal, quantity is the positive amount moved internally;
`warehouse_delta` is zero for moves within a warehouse. In an endpoint, a null `location_id` denotes
the unlocated pool; a null endpoint denotes a side without a warehouse
endpoint. Expected receipts and old balances without a movement do not
produce journal rows. The v1 list preserves its existing movement kinds;
read located allocation and settlement evidence through the reservation
resource below. Use the stock read for current availability.

## Reserve, release and consume stock at an explicit location

| Method and path | Grant | Request and success |
|---|---|---|
| `POST /warehouses/{warehouse_id}/stock-reservations` | `inventory.warehouse-stock.reserve` | `reservation_id`, `location_id`, `expected_revision`, `sku`, optional `revision`, `quantity`, `business_reference`. Returns the recorded allocation. |
| `GET /warehouses/{warehouse_id}/stock-reservations/{reservation_id}` | `inventory.warehouse-stock.reservation.read` | `200` with `allocation` and nullable `settlement`. |
| `PUT /warehouses/{warehouse_id}/stock-reservations/{reservation_id}/settlement` | `inventory.warehouse-stock.settle` | `action` (`release` or `consume`) and `reason`. Returns the recorded settlement. |

Review the exact item and one active location and submit at the reviewed
layout revision. The owner takes only free physical stock from that bin:
`allocated = min(requested, bin free)` and `shortage = requested - allocated`.
For example, requesting 7 EA from a bin with 6 free holds 6 and records a
shortage of 1, even if another bin or the pool has more. Expected receipts
are excluded. No stock moves, and the original physical count stays at 6.
The stock read reports 6 reserved and 0 available in that bin. `quantity`
uses the same canonical `"1"` through `"1000000"` whole-EA strings as
putaway. A missing balance yields zero allocated for that command, without
creating a physical count. The historical shortage is not replenished
automatically. To pursue it, explicitly choose another reservation ID and
quantity after reviewing current demand and stock.

Release restores the entire allocated quantity to the free balance in the
same bin. Consume removes that quantity from physical stock and clears
the hold; it does not change the bin's free amount. Consumption can post a
partial allocation and does not declare the original demand fulfilled.
Release can close a zero allocation; consume requires a positive allocation.
Both are terminal, and a settled allocation cannot be reopened. A new
layout revision is not required for settlement: the owner uses the original
bin, item and quantity. Transfers, reversals and returns can move only free
stock, and a bin with held stock cannot be deactivated.

For each mutation, `201` means newly recorded and `200` means replay. Retain
the client-generated reservation UUID and original intent for retry after
an uncertain outcome. The reservation UUID is scoped to the tenant,
organization and warehouse, separately from placement and transfer UUIDs.
There is a single settlement slot per reservation. A changed intent or
actor for a committed command returns `409`. A different authorized actor
can make the initial settlement. The read shows the actor, recording time
and business reference for the allocation, and actor, recording time, reason,
quantity and signed physical delta for the settlement. The allocation result
always reports the original allocation and shortage; only an unsettled
allocation is still held. `business_reference` is audit text, not an
authorization grant or a validated Sales/Manufacturing order link.

## Count and reconcile a bin

| Method and path | Grant | Result |
|---|---|---|
| `GET /warehouses/{warehouse_id}/stock?location_id=…&sku=…` | `inventory.warehouse-stock.read` | For an existing balance at the selected active location, `count_snapshot` accompanies physical, reserved and free stock. |
| `POST /warehouses/{warehouse_id}/stock-counts` | `inventory.warehouse-stock.count.record` | Saves the observation and signed variance; `201` on first commit, `200` on replay. |
| `GET /warehouses/{warehouse_id}/stock-counts` | `inventory.warehouse-stock.count.read` | Count evidence in ascending UUID order, with `limit` (1–50, default 50) and `after` from `next_after`. Pass `location_id` and `sku` together to select one position; optionally add its `revision`. |
| `GET /warehouses/{warehouse_id}/stock-counts/{count_id}` | `inventory.warehouse-stock.count.read` | Saved count and posting status. |
| `PUT /warehouses/{warehouse_id}/stock-counts/{count_id}/reconciliation` | `inventory.warehouse-stock.count.reconcile` | Posts one adjustment with `movement_id` and `reason`; `201` on first commit, `200` on replay. |
| `GET /warehouses/{warehouse_id}/stock-counts/{count_id}/reconciliation` | `inventory.warehouse-stock.count.read` | Posted ledger movement with signed delta, actor, recording time, reason, original snapshot revisions and before/after quantities. `404` until posted. |

Select one exact catalog position using Stock Directory or the warehouse
stock read. Read the exact bin before counting. Copy the `count_snapshot`
(warehouse layout revision and balance revision) into the submission with
the bin and catalog identity, a new `count_id`, `unit: "EA"`, the canonical
whole-EA string `observed_physical`, and a reason. A recorded zero is valid.
If the stock read has no balance evidence, there is nothing to reconcile:
this workflow does not create a stock position. Unlocated pools and
fractional, lot/serial and special stock are outside this workflow.

For example, with 20 EA on record and 18 physically present, the worker saves
an observation with variance `"-2"`. Stock still shows 20 EA. An actor with
the reconciliation grant reviews the observation and explicitly posts the
adjustment, after which the count links to a single `stock-count-adjustment`
movement and stock shows 18 EA. A `matched` count needs no movement.
`discrepancy` reports historical evidence awaiting resolution and does not
promise the balance is still eligible to post. A fresh read cannot retroactively
make an old observation current. Use the count's reconciliation link for
adjustment audit; the existing v1 movement journal keeps its closed set of
movement kinds for existing readers. Corrections use a new physical count
and, if needed, a new compensating adjustment; posted records are retained.

Keep the original identifiers, intent and verified actors for retries after
an uncertain result. On `409`, `stale_snapshot` requires a fresh snapshot and
recount, including if movements changed the bin and later restored its
original quantities. `reservation_conflict` means the observed physical
quantity cannot cover the current holds; the owner preserves both the
observation and the holds. Resolve the commitment separately and recount.
`replay_conflict` means a changed or already-posted command or a reused
movement ID; read the saved facts before starting another action.
`inactive_position` means the bin is no longer eligible, and `no_discrepancy`
means there is nothing to post. The usual scoped `403` and `404` rules apply.
The adjustment changes physical and free stock by the same signed amount
without changing reservations, expected receipts, valuation or any other
position.

Re-run `provision-warehouse` to create the scoped count indexes. Existing
located balances start at revision zero without a backfill. All located
balance writes advance that position's revision under the existing warehouse
fence. The adjustment, updated balance and count's movement reference commit
together. Include `stock_counts` with layouts, balances and `stock_movements`
in the same backup/restore point and retain them together for audit and replay.
Upgrade all Inventory writers before enabling count grants. An older binary
can continue using the balances but cannot serve count records or advance
stock revisions. A rollback with intervening old-writer activity requires
fresh stock observations and new count IDs before resuming; never reconcile
previously unposted counts after that interval.

## Storage and compatibility

Inventory stores the location identity on the affected balance and on the
source/destination of immutable `stock_movements` entries. Both balance
updates and the movement evidence commit in one MongoDB transaction. The new
location-keyed rows are outside the original reservation pool, and existing
unlocated rows retain their address and representation. Layout provisioning
is additive. There is no migration of quantities or backfill of movements.
Located reservations use the same balance counters and the same warehouse
write fence as placement, transfer and deactivation. The balance change and
each immutable allocation or settlement fact in `stock_movements` commit
in one MongoDB transaction. Keep both facts and the matching balances and
layouts together in Inventory backup and restore, including zero and settled
allocations for retry identity. Before rolling back to a binary without
located reservations, stop new commitments and settle existing holds through
this API; the old owner cannot settle them and rejects located balances
with outstanding holds. Return any placed free stock first if the older
service must allocate it from the pool.

This slice supports whole-EA catalog placement and transfers with the
existing representation. The transfer detail adds evidence to both existing
ledger rows without a migration or backfill. Restore both rows together
with their balances and layouts. A rollback to a count-aware version without
the detail API preserves existing journal entries and stock revisions, but
new postings written by that version have no reconciliation snapshots.
Finish retries for commands with new request fields on a version that
supports them. The v1 receipt, reservation, production and dispatch flows
still pin their stock or
holds to a warehouse; a transfer only moves free located stock, so they are
unaffected.
The [located order lifecycle](README.md#review-and-settle-a-located-order-commitment)
records verified Sales line commitments and their Inventory-only terminal
settlement separately from individual bin reservations. The existing v1
cancellation, production and ship-complete contracts address unlocated pool
holds. Keep those claims separate. Later receipt assignment to located
shortages requires an explicit destination and commitment reference.
Fixed receipt locations, automatic picking, special stocks, lot/serial
tracking and negative-stock exceptions remain separate.
The legacy local `articleId` fixture and isolated exact-decimal rehearsal are
outside the transfer and placement contract.

## Managed Kanban from warehouse stock

The [owner OpenAPI](../../contracts/openapi/inventory-v1.yaml) and [1000 EA example](../../contracts/examples/inventory/managed-kanban-v1.json) cover Inventory's managed-stock slice of [#445](https://github.com/erp4us-org/erp4us/issues/445) / [#581](https://github.com/erp4us-org/erp4us/issues/581). A line operator signals an empty container; a warehouse operator can see which refill is outstanding and post it after checking the exact stock positions.

| API (under `/v1/inventory/kanban`) | Permission | Use |
|---|---|---|
| `PUT /replenishment-points/{point_id}` | `inventory.kanban.setup` | Choose a stable point UUID and submit `setup` with `expected_revision: 0`. Create a point for two distinct active bins (in one or two active warehouses), an exact Inventory SKU/revision and a whole-EA container size. |
| `GET /replenishment-points/{point_id}` | `inventory.kanban.read` | Read current terms, revision and active status. |
| `POST /requests` | `inventory.kanban.signal` | Send `signal`. Keep the same request UUID for retries of one empty-container occurrence, including retries after disconnect. A later empty-container occurrence needs a new UUID. |
| `GET /requests`, `GET /requests/{request_id}` | `inventory.kanban.read` | Find outstanding and completed work. Filter by exact `point_id` and/or `status`, and pass `next_after` as `after` with the same filters. |
| `PUT /requests/{request_id}/fulfillment` | `inventory.kanban.fulfill` | Submit `fulfill` for the frozen positions to move one full container. Requires current layout and stock revisions for both positions; there is no partial fulfillment. |

Use the standard verified tenant and organization selectors. Grant each operation separately in Inventory's trusted identity policy. The stock and journal read routes retain their own grants. Read the exact SKU/revision at each location with `GET /warehouses/{warehouse_id}/stock`; reuse its `count_snapshot`. For an active destination with no balance, use the destination location's `warehouse_revision` with `stock_revision: 0`. Zero also represents the revision of an existing historical unversioned position. For a transfer within one warehouse the two layout revisions must agree.

The signal freezes the point revision and its terms. It has no stock effect. To disable a point, send its unchanged terms with `active: false` and the current `expected_revision`. This blocks new signals and fulfillment of outstanding requests. When active again, outstanding requests still use their original terms. A refill from a later signal uses the newly configured terms. Stock that is reserved for other work is unavailable to Kanban. For example, 1800 EA physical with 900 EA reserved leaves 900 EA free, so a 1000 EA request remains outstanding.

Completion and the transfer commit in one transaction. If a reply is lost or the owner returns `503`, the client has an unknown outcome until an authorized read or exact retry confirms it. The original actor replays the original command; a different actor or changed replay conflicts. If the read shows an outstanding request after a rejected attempt, review point status, layout revisions and free stock before making another fulfillment attempt. Do not retry with a new signal UUID to recover a missing reply. `completed` means that the named movement was posted, even if a separate compensating movement is later issued.

Use `completion.movement_id` with the stock movement journal and look for `references.business_reference` equal to `kanban:<request_id>`. For a cross-warehouse movement, `GET /warehouses/{warehouse_id}/stock-transfers/{movement_id}` on either warehouse exposes the paired evidence. This flow records a managed stock transfer; it does not infer withdrawals at the destination, manage untracked consumption points, change financial ownership, procure, manufacture or post to Finance. Service-only work has no replenishment point.

Run the existing `provision-warehouse` command before serving the new operations. It adds `kanban_points` and the scoped request indexes without converting existing balances or journals. Keep both collections and the stock/journal collections in the same Inventory backup. An older binary has no Kanban routes; retain these collections on code rollback and suspend Kanban commands until the new binary returns. Do not manually repost outstanding work through generic stock transfers during rollback.
