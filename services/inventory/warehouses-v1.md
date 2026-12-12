# Inventory warehouse layout and stock

Refs #526, #445, #24, #322, #345. An inventory steward can configure a site
and its bins; a stock viewer can distinguish bin evidence from stock known
only at warehouse level. A service-only company can leave the catalog empty.
The [Inventory OpenAPI contract](../../contracts/openapi/inventory-v1.yaml)
provides the operation IDs and wire schemas for UI and SDK clients.

Run `inventory provision-warehouse` against the Inventory replica set before
using this API. It is repeatable and creates scoped indexes in
`warehouse_layouts` and `balances`. The Inventory `serve` role exposes the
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
4 held and 6 free. Label the pool explicitly: existing reservation,
planning, receipt, production, dispatch and threshold contracts operate on
their original warehouse-pool balances. Stock at a location is visible as
free stock but does not become eligible for legacy allocation until it is
returned to the pool. The `GENERAL` location starts without any stock.

Use the reviewed layout revision and a new UUID for each intentional posting.
`quantity` is a canonical whole-EA string from `"1"` through `"1000000"`.
Keep the original request and UUID for uncertain `503` results. Exact replay
requires the original verified actor and scope and returns the same
acknowledgment even after layout edits. A changed intent under the same UUID,
stale revision, inactive layout/location, missing physical evidence or
insufficient free stock returns `409`. No write grants can be inferred from
a successful query. Refresh stock after posting; the result acknowledges the
movement and is not a current stock snapshot.

## Storage and compatibility

Inventory stores the location identity on the affected balance and on the
source/destination of one immutable `stock_movements` entry. Both balance
updates and the movement commit in one MongoDB transaction. The new
location-keyed rows are outside the original reservation pool, and existing
unlocated rows retain their address and representation. Layout provisioning
is additive. There is no migration of quantities or backfill of movements.
To roll back the owner binary, stop normal putaway requests and return any
placed stock through this API before switching back if the older service must
allocate it.
Retain the layout, balance and movement data in the Inventory backup; an
older binary has no reader for the location buckets.

This slice supports whole-EA catalog stock with the existing representation.
Fixed locations for future receipts, bin-aware picking/reservations, general
inter-bin and inter-warehouse transfers, special stocks, ownership/valuation,
lot/serial tracking, Kanban and negative-stock exceptions are separate work.
The legacy local `articleId` fixture and isolated exact-decimal rehearsal are
outside the stock placement contract.
