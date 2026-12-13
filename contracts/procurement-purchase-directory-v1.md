# Procurement purchase order numbers and directory

A buyer with `procurement.purchase-order.read` can enter `PO-00000042` in the
[purchase order directory](openapi/procurement-v1.yaml), find the issued order,
review its frozen supplier, quantities and EUR prices, and open the saved batch
using its `plan_id`. Exact supplier code, supplier UUID and SKU filters work
without consulting current master data. Filters combine on the same purchase order.
The only supported order state is `issued`. Proposals and manual drafts remain
non-binding and are not listed or numbered. The internal configured-unit exact
issuance rehearsal is outside this v1 runtime contract.

Procurement allocates `PO-00000001`, `PO-00000002`, and so on per verified tenant
and organization, with one number per supplier order in the issued batch. The
decimal sequence has at least eight digits, grows as needed, and does not reset
or recycle. It is not a fiscal numbering scheme. The counter advance and batch
are committed together on the Procurement MongoDB replica set. On an uncertain
response, retry the same issue command as the same actor; no second assignment
is made. Issue and exact replay of numbered batches return `Purchase-Order-Numbers`,
a comma-separated list in the same order as the `purchase_orders` response array.
The existing JSON bodies, events and receipt source keys retain their UUID-based
contracts.

The directory returns `purchase_order_number: null` for pre-existing issued
orders. Show an unnumbered label and use the UUIDs for links and actions. Those
orders are still searchable by supplier and SKU. There is no backfill and exact
replay does not retrofit a number.

## UI and SDK adoption

Use `GET /v1/procurement/purchase-orders` with the authorized scope, exact
filters and the returned `next_cursor`. Reset pagination when filters or scope
change. Read the issue response header where available, or look up a returned
`purchase_order_id` in the directory to retrieve its display number. Keep decimal
strings exact for totals. Use `plan_id`, `order.purchase_order_id` and `purchase_line_id` to open
the existing batch, supplier confirmation and receipt detail routes. The
directory reports observed receipt facts with their sequence and timestamp where
supported; `unknown` with null values means evidence is unavailable, including
when the projection is disabled or behind a known gap. Display unknown as
unknown. Do not derive remaining quantity, receipt completeness, cancellation or
closure from these fields. The existing opt-in line lifecycle evidence, including
synthetic attestations, keeps its separate contract (#257).

## Upgrade and rollback

Startup adds scoped indexes to the issued batch collection and provisions
`purchase_order_sequences`. Back up and restore the issued batches and sequence
collection together at a consistent point. If a number collides, issuance fails
without committing the batch or advancing the counter; investigate database
consistency before retrying. Do not reset counters or drop indexes to continue.
Older binaries can read the stored batches, but issue unnumbered orders; pause
issuance during rollback if every newly issued order must have a number. Retain
the added fields, indexes and counters for re-upgrade.
