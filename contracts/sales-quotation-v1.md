# Sales quotation v1

A seller issues an offer (one line, EUR), records the customer's decision and converts an accepted
offer into a draft Sales order with the same snapshot. Multiple lines, other currencies, partial
acceptance and amending issued offers are not supported; unsupported input is rejected.

## HTTP

Under `/v1/sales/quotations` ([openapi/sales-v1.yaml](openapi/sales-v1.yaml)):

| Operation | Grant | Body → result |
|---|---|---|
| `POST` (collection) | `sales.quotation.draft.write` | `{id, offer}` → `201`; exact retry → `200` |
| `GET`, `GET /{id}` | `sales.quotation.read` | page (`limit` 1–50, `after`) or quotation |
| `PUT /{id}` | `sales.quotation.draft.write` | `{expected_revision, offer}` → `200` |
| `POST /{id}/issue` | `sales.quotation.issue` | `{expected_revision, valid_until}` → `200` |
| `POST /{id}/accept`, `/decline` | `sales.quotation.record-decision` | `{expected_revision}` → `200` |
| `POST /{id}/conversion` | `sales.quotation.convert` + `sales.order.draft.create` | `{expected_revision, command_id, order_id}` → `201`; exact retry → `200` |

`offer` is exactly `customer_id`, `sku`, `product_revision` and `quantity` (whole `EA` from 1 to
1000, e.g. `{"value": "3", "unit": "EA"}`); drafting also needs read access to that customer and
product in Master Data. Responses carry the same `customer`, `line` (`quantity`, `unit_price` per
1 EA, `net`), `currency` and `total` snapshots as a Sales order.

## Lifecycle

- `draft` (editable, fresh snapshots on each edit) → `issued` (frozen; gets a `SQ-00000001`-style
  number from its own series and records issuer and time) → `accepted` or `declined` (terminal).
- An undecided issued offer reads as `expired` from `valid_until` on (exclusive; computed on read,
  no background job). Expired and declined offers cannot be converted. To change an issued offer,
  create a new draft.
- Conversion inserts an ordinary Sales draft order copying the accepted snapshot, with
  `source_quotation {id, quotation_number, accepted_revision}`, in one transaction with the
  quotation update. It does not number, confirm or emit an event; order confirmation stays the
  commitment point.

## Errors

`400` malformed, `401` identity, `403` grant, `404` not in scope, `409` stale revision, wrong state
or reused ID, `413`/`415` body, `422` invalid offer or `valid_until`, `503` dependency unavailable.
After an uncertain response, reload before acting again (or retry a conversion with the same
command).
