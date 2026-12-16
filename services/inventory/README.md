# Inventory

Owns warehouses and locations (bins), stock balances, the stock movement journal, reservations for
confirmed Sales lines, material plans (netting component needs against stock), goods receipts and
the shortage handoff to Procurement, and shipments of Sales orders from reserved stock. A
reservation is not a purchase.

## Roles

The binary takes the role as its first argument: `serve` (HTTP API), `provision-warehouse` and
`provision-stock-threshold` (create indexes; idempotent, run before `serve`), `seed-preview`,
`provision-consumer` / `consume` (Sales order confirmed, changed and cancelled events → reservations),
`consume-purchase-orders` / `relay-purchase-receipts` (issued purchase orders in, receipts and
shipments out), `relay-plans` /
`relay-exact-plans` (publish material-plan shortages from the outbox), and
`relay-shortage-notifications` (opt-in shortage alerts). With no argument it is a stdin fixture
used by `tests/integration/inventory.py`. Run locally with `compose.inventory.yaml`; test with
`cargo test -p inventory` and `tests/integration/inventory*.py`.

## HTTP API

Contracts: `contracts/openapi/inventory-v1.yaml` and `inventory-v2.yaml`. Under `/v1/inventory`:

- `warehouses`, `warehouses/{id}/locations` – layout. Codes are immutable and unique; every write
  sends the current warehouse `expected_revision` (`409` on a stale revision). A location with
  active children or stock cannot be deactivated; at most 256 locations per warehouse.
- `stock`, `warehouses/{id}/stock`, `stock-placements`, `stock-transfers` (+ `reversals`),
  `stock-movements`, `stock-counts` (+ `reconciliation`), `stock-reservations` (+ `settlement`),
  `stock-threshold`
- `order-admissions/{order_id}/{line_id}` (+ `settlement`, `fulfillment`) – commit located stock to
  a confirmed Sales line
- `sales-orders/{order_id}/stock-coverage` – per open order line: needed, reserved, outstanding and
  the article's stock (read by Procurement for what an order is missing)
- `purchase-orders/{purchase_order_id}/receipts` – receive an issued purchase order fully or
  partly; free stock goes to short reservations, earliest Sales delivery date first, then the
  oldest reservation. More than is open is `422`.
- `sales-orders/{order_id}/shipments` – per line ordered, shipped, ready (reserved) and outstanding,
  and the order's shipments; `POST` ships full or partial line quantities from reserved stock only
  (more is `422`), books the physical stock out and numbers the delivery note (`DN-…`). Articles
  Master Data marks `serial_numbered` ship with one serial number per unit, once per article
  (`409` for a number shipped before); Master Data is read with the caller's token
- `article-stock?sku=&product_revision=` – per warehouse: stock, waiting order lines in allocation
  order and open purchase orders of one article
- `stock-corrections` (+ `preview`) – book a count of one article as one correction, or its
  opening stock: found pieces go to waiting order lines, missing ones come from free stock and
  then from the order lines served last, which the result names
- `stock-imports` (+ `{id}`, `{id}/apply`) – opening or counted stock from one CSV or XLSX file
  (`sku`, `quantity`, optional `product_revision`, `reason`): the upload only checks every row as a
  correction preview; apply books each differing row as one guarded correction
- `reservations/{order_id}/{line_id}` and its `material-plan` (shortages, procurement handoff,
  purchase-order receipts)
- `kanban/replenishment-points`, `kanban/requests`
- `/v2/inventory/warehouses/{id}/exact-stock`; `/health/live`, `/health/ready`

Each operation needs its own grant (`inventory.warehouse.read|write`, `inventory.reservation.read`,
`inventory.warehouse-stock.reserve|settle`, `inventory.purchase-receipt.write`, `inventory.shipment.write`, `inventory.stock-correction.write`, `inventory.material-plan.send`,
`inventory.stock-threshold.read`, `inventory.kanban.*`, ...).

Events: consumes `sales` order confirmations, changes and cancellations (the latest revision wins; a line already held by warehouse work is not changed and the order is recorded as blocked in `sales_orders`); consumes Procurement purchase order issued/cancelled events; publishes material-plan shortages
(`contracts/schemas/nats-inventory-material-plan-netted-v1.json`), purchase receipts
(`nats-inventory-purchase-receipt-recorded-v1.json`) and shipments
(`nats-inventory-shipment-recorded-v1.json`) via the outbox. A shipped line keeps `requested` as
what is still to ship; Sales order changes to a shipped line are blocked.

## Configuration

| Variable | Meaning |
|---|---|
| `INVENTORY_MONGO_URI` | MongoDB (replica set, own `inventory` database) |
| `INVENTORY_TENANT_ID`, `INVENTORY_ORGANIZATION_ID`, `INVENTORY_WAREHOUSE_ID` | The default company and its warehouse (seed, stock-threshold, plan relay). The Sales order and purchase order workers serve every company: this one in its configured warehouse, any other in its one active warehouse from `/v1/inventory/warehouses`; the receipt relay publishes every tenant |
| `ERP4US_IDENTITY_POLICY`, `ERP4US_ISSUER_JWKS` | Grants and token verification keys |
| `ERP4US_BIND` | Listen address (default `127.0.0.1:8093`) |
| `NATS_URL`, `NATS_PASSWORD` | Broker connection (workers and relays only) |
| `INVENTORY_COUNT_UNIT` | Unit of whole-piece stock (default `EA`); must match Sales and Procurement |
| `INVENTORY_SALES_ADMISSION_PEER` | Sales `host:port` for order admissions; unset → admissions return `503` |
| `INVENTORY_STOCK_RUN_MANUFACTURING_PEER` | Manufacturing authority for stock-run postings |
| `INVENTORY_SHORTAGE_NOTIFICATION_ACTOR_ID` | Service actor for opt-in shortage alerts |
| `ERP4US_INVENTORY_RECEIVING_PROOF`, `ERP4US_INVENTORY_AUTOMATION_PROOF`, `ERP4US_AUTOMATION_PRODUCTION_PROOF`, `ERP4US_PREVIEW_EXECUTION` | `1` enables opt-in flows; default off |

## Invariants

- Balance changes and their `stock_movements` entries commit in one transaction. Back up and
  restore layouts, balances, movements, counts and reservations together.
- Only free stock at active locations can be committed; expected receipts never count as available.
- Commands are idempotent per scoped key: an identical retry returns the original result; a changed
  intent returns `409`.
