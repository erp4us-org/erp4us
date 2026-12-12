# Inventory warehouse layout and stock

Refs #526, #445, #24, #322, #345. An inventory steward can configure a site
and its bins; a stock viewer can distinguish bin evidence from stock known
only at warehouse level. A service-only company can leave the catalog empty.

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
location with active children or a stock balance cannot be deactivated. A
warehouse with active locations, existing stock evidence, or links to the
legacy runtime cannot be deactivated in this version. Records can be
reactivated when their ancestors are active. Historical IDs are retained.

`400` means invalid input or parent, `401` missing/invalid identity, `403`
missing scoped grant, `404` no such reference in that scope, and `503`
unavailable storage (including missing provisioned indexes). Request body
limits and JSON content type follow the Inventory HTTP adapter (`413` and
`415`). On uncertain layout write outcomes, re-read by ID or code before
submitting another write. Responses are `Cache-Control: no-store`.
