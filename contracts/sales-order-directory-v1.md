# Sales order numbers and directory

A Sales reader can enter `SO-00000042` to recover an order and its frozen customer and line snapshots. A customer code, customer ID, or line SKU searches the snapshots without consulting any upstream service. For example, an unnumbered legacy order can still be found by customer code or its technical order UUID.

## Combined directory for SDK and Workspace adoption

Use the [Sales OpenAPI operation `searchCombinedSalesOrderDirectory`](openapi/sales-v1.yaml):

- `GET /v1/sales/order-directory/combined?order_number=SO-00000042` resolves an exact, case-sensitive business number without requiring the technical UUID. Zero matches return `200` with `{"items":[],"next_after":null}`. One match returns one row. Multiple visible matches return `409` with `{"code":"ambiguous_order_number"}`; no row is selected, even with `limit=1`. Do not send `after` on a number lookup.
- `GET /v1/sales/order-directory/combined?limit=25` lists both record types in one page, including drafts. Other exact filters are `order_id`, `customer_id`, `customer_code`, and `sku` (any captured line). Use at most one filter. Omit `limit` for 25; allowed values are 1–50. Pass a non-null `next_after` as `after` with the same scope and filter. Treat the cursor as opaque: it encodes the last row's canonical UUID and kind, ordered by UUID ascending, then `legacy` before `partial-delivery`. A cursor excludes the last row; these are live pages, not a transaction snapshot across requests.
- Each row has `kind`, `order_number` (nullable), and `order`. Open `legacy` rows at `GET /v1/sales/orders/{id}` and `partial-delivery` rows at `GET /v1/sales/partial-orders/{id}`. The `order` object matches that route's detail response. Use `(kind, order.id)` as the row identity: client-supplied UUIDs can overlap between the two stores. A single-line record remains `legacy` even if it carries explicit shipment terms. Confirmation is a Sales fact; the directory does not report stock, reservations, dispatch or remaining delivery.
- Both list and lookup require a verified bearer, the existing tenant and organization headers and `sales.order.read` in that scope. Foreign and sibling-organization records are excluded before lookup or pagination. Read grants do not authorize any commands.

Partial-delivery rows are included when the same `ERP4US_PARTIAL_FULFILLMENT_REFERENCE=1` setting that enables their detail API is active. The original `GET /v1/sales/order-directory` and `GET /v1/sales/orders` still return only single-line orders with their existing response formats and UUID cursors. No client migration is required. Rollback removes the combined reader; retain both collections and the shared sequence. The additional read indexes need no data rewrite.

## Number allocation

Sales assigns `SO-00000001`, `SO-00000002`, and so on when it commits confirmation. Each verified tenant and issuing organization has one Sales order series shared by single-line and partial-delivery orders. The decimal sequence is padded to at least eight digits, grows as needed, and does not reset or recycle. Gaps are allowed; this is neither an invoice nor a fiscal series. A number is immutable once committed. The technical UUID remains the identity used by existing HTTP commands and events. Single-line confirmation returns the number in `Sales-Order-Number`, including on an exact replay; partial-delivery confirmation returns it in the body.

Drafts have no final number. Orders already confirmed before the change remain unnumbered, including on confirmation replay. There is no historical backfill. Pre-existing drafts receive a number on their first successful confirmation with the new service. The directory explicitly returns `order_number: null` for the first two cases.

The upgrade adds indexes and a Sales-owned counter collection. Confirmation requires a MongoDB replica set; the counter increment, confirmation and outbox entry commit together. If the result is uncertain, repeat the exact confirmation command. Preserve the counter collection with orders and the outbox in a consistent backup and restore. Dropping or restoring it separately is unsupported.

An older binary can read the stored orders and continue relaying their outbox records. A rollback must stop new confirmations if numbering is to remain continuous: the older binary confirms without numbering, and those confirmations stay unnumbered on re-upgrade. Preserve the added fields, indexes and counters during rollback.
