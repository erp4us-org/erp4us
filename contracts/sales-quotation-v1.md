# Sales quotation v1 — owner and adoption contract

Refs #540, #27, #322, #345 and #449; [SAL-001](../docs/requirements/catalog/SAL.yaml),
[PROC-02/03](../docs/processes/catalog.yaml), [ADR 0007](../docs/adr/0007-business-foundation-policies.md).

A seller can answer “Which offer did the customer accept, and is there already an order?”
For example, issue an offer for 10 EA at EUR 2490.00 per EA, record the customer's
acceptance, and open the resulting draft order with the same EUR 24900.00 total.
An hourly service quote, multiple lines, alternate currencies, partial acceptance
and amended issued terms require a broader Sales model. This API rejects
unsupported fields and quantities without creating an incomplete order.

## HTTP and permissions

All paths start at `/v1/sales/quotations`. As with orders, use the bearer
credential and `X-Erp4us-Tenant` / `X-Erp4us-Organization` selectors. Sales
verifies both scope and permissions. Grant the following operations explicitly:

| Method and suffix | Permission | Request and success |
|---|---|---|
| `POST /` (collection, without trailing slash) | `sales.quotation.draft.write` | `{id, offer}` → `201` quotation; original creator's exact retry → `200` with the original draft |
| `GET /`, `GET /{id}` | `sales.quotation.read` | `200` page or quotation |
| `PUT /{id}` | `sales.quotation.draft.write` | `{expected_revision, offer}` → `200` updated draft |
| `POST /{id}/issue` | `sales.quotation.issue` | `{expected_revision, valid_until}` → `200` issued quotation |
| `POST /{id}/accept`, `POST /{id}/decline` | `sales.quotation.record-decision` | `{expected_revision}` → `200` quotation with recorded customer decision |
| `POST /{id}/conversion` | `sales.quotation.convert` and `sales.order.draft.create` | `{expected_revision, command_id, order_id}` → `201` order draft, exact retry → `200` with the same original order draft |

`offer` input contains exactly `customer_id`, `sku`, `product_revision` and
`pieces` (canonical string `1`–`1000`). Draft creation and replacement also
require the existing upstream read grants for the resolved customer and product.
Responses contain `id`, `revision`, `status`, `created_at`, `updated_at` and
`offer` (the same `customer`, `line`, `currency` and `total` snapshots as a
Sales order). The list uses `?limit=25&after={uuid}`, limits of 1–50, exclusive
UUID ordering within the verified scope, and `{items, next_after}`.

## Lifecycle and history

Revision 1 is a draft with a client-generated UUID. A draft replacement uses
the current revision and takes fresh owner snapshots. After issue, edits stop:
record the outcome of that exact issued revision. Issuance assigns a
`SQ-00000001`-style `quotation_number` from a separate tenant/company sequence,
gap tolerance per ADR 0007, and records the issuing actor and time.
`valid_until` is a future RFC 3339 instant and is exclusive. An undecided
issued offer reads as `expired` at or after that instant; no background job or
write is needed. A decision made before the cutoff is retained after it.
`accepted` and `declined` are terminal customer decisions, recorded with the
verified actor, timestamp and resulting revision. Expired or declined offers
cannot be converted. To revise an issued or expired offer in this slice, create
a new draft; the original issued snapshot remains readable.

Conversion uses the accepted revision. A single MongoDB transaction records
the conversion on the quotation and inserts an ordinary Sales draft that
copies the accepted snapshot (with its own order and line IDs). The order's
optional `source_quotation` contains `id`, `quotation_number` and
`accepted_revision`. The quotation stays `accepted`, advances its revision and
exposes `conversion.order_id`. The same actor, command ID, expected accepted
revision and order ID replay the original draft even after order confirmation.
A different conversion or an order ID already in use conflicts. Conversion
does not allocate an `SO` number, emit an event or confirm the order. The
existing order confirmation operation and event remain the commitment boundary.

## Client behavior

Keep UUIDs stable across retries; use UUIDs with the verified scope for
bookmarks and display the issued number for people. Preserve decimal strings
and the saved snapshots. Show actions for the returned status and grants,
and submit the revision displayed to the seller. Redisplay owner data on `409`
(stale revision, invalid state, reused identity, or different conversion).
After an ambiguous edit, issue or decision response, reload the quote before
offering a new action. After an ambiguous conversion, retry the same command,
or load the linked order if already converted. Use the existing order read and
confirmation grants separately. Do not treat issuing as customer delivery,
acceptance as confirmation, or conversion as an inventory commitment.

Failures follow existing Sales conventions: `400` malformed input or scope,
`401` missing/invalid identity, `403` missing grant, `404` absent in scope,
`409` state/revision/identity conflict, `413` body too large, `415` wrong
media type, `422` invalid offer or validity instant, `503` dependency unavailable.
This is additive to Sales v1; older orders omit `source_quotation`. Roll out
with the Sales owner and opt-in operation grants. Sales initializes its own
collections and indexes; existing orders need no backfill. Retain the quote
collection, counters and orders together in Sales backups.
