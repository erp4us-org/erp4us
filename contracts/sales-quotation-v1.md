# Sales quotation v1

A seller drafts an offer with 1 to 50 lines in EUR, issues it, prints it as PDF, records the
customer's decision and converts an accepted offer into a draft Sales order with all its lines. Other currencies, partial acceptance and amending issued offers are not supported;
unsupported input is rejected.

## HTTP

Under `/v1/sales/quotations` ([openapi/sales-v1.yaml](openapi/sales-v1.yaml)):

| Operation | Grant | Body → result |
|---|---|---|
| `POST` (collection) | `sales.quotation.draft.write` | `{id, offer}` → `201`; exact retry → `200` |
| `GET`, `GET /{id}` | `sales.quotation.read` | page (`limit` 1–50, `after`) or quotation |
| `PUT /{id}` | `sales.quotation.draft.write` | `{expected_revision, offer}` → `200` |
| `POST /{id}/issue` | `sales.quotation.issue` | `{expected_revision, valid_until}` → `200` |
| `POST /{id}/accept`, `/decline` | `sales.quotation.record-decision` | `{expected_revision}` → `200`; same decision retried → `200` |
| `GET /{id}/pdf` | `sales.quotation.read` | `application/pdf` of an issued quotation |
| `POST /{id}/conversion` | `sales.quotation.convert` + `sales.order.draft.create` | `{expected_revision, command_id, order_id, delivery_date?}` → `201`; exact retry → `200` |

`offer` is `customer_id`, `lines` (1–50) and an optional document `discount_percent`. Each line is
`sku`, `product_revision`, `quantity` (whole `EA` from 1 to 1000, e.g. `{"value": "3", "unit": "EA"}`),
an optional `unit_price` (EUR per `per` whole EA, e.g. per 100 EA; omitted, the catalog price is used) and an optional
`discount_percent` (`"0"`–`"100"`, at most two fractional digits). Drafting also needs read access
to that customer and the products. Responses carry `customer`, `lines` (with `net` each),
`currency`, `subtotal`, an optional `discount {percent, amount}` and `total`; the rounding rule is in
the OpenAPI `QuotationOffer` description. See
[examples/sales/quotation-multi-line-v1.json](examples/sales/quotation-multi-line-v1.json).
Quotations saved with one line before this shape read as a one-line offer.

## Lifecycle

- `draft` (editable, fresh snapshots on each edit) → `issued` (frozen; gets a `SQ-00000001`-style
  number from its own series and records issuer and time) → `accepted` or `declined` (terminal).
- An undecided issued offer reads as `expired` from `valid_until` on (exclusive; computed on read,
  no background job). Expired and declined offers cannot be converted. To change an issued offer,
  create a new draft.
- The PDF is rendered on each read from the issued snapshot, number, issue date and validity, so it
  is the same for every read; drafts have none. It is not stored in Documents.
- Accept and decline after `valid_until` are rejected with `422`.
- Conversion inserts an ordinary Sales draft order copying the accepted snapshot (every line with
  quantity, price, line discount and net, the document discount and the totals; lines get new
  IDs), an optional `delivery_date` (`YYYY-MM-DD`, not in the past, else `422`) and
  `source_quotation {id, quotation_number, accepted_revision}`, in one transaction with the
  quotation update. It does not number, confirm or emit an event; order confirmation stays the
  commitment point. The order can then be changed or cancelled until something ships (see the
  OpenAPI order operations and [examples/sales/order-change-v1.json](examples/sales/order-change-v1.json)).

## Errors

`400` malformed, `401` identity, `403` grant, `404` not in scope, `409` stale revision, wrong state
or reused ID, `413`/`415` body (32 KiB), `422` invalid offer or `valid_until`, expired offer, or a
delivery date in the past, `503` dependency unavailable. All errors are
`application/problem+json`.
After an uncertain response, reload before acting again (or retry a conversion with the same
command).
