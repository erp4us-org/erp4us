# Ship-complete dispatch v1

A dispatcher ships **all** outstanding pieces of a confirmed Sales line that was confirmed with
`shipment_terms: "ship-complete"`. Sales owns the dispatch record; Inventory owns the stock posting.
Partial shipment, carrier handoff, customer acceptance and returns are not part of this contract.

## HTTP (Sales)

`POST` and `GET /v1/sales/orders/{order_id}/lines/{line_id}/dispatch` – see
[openapi/sales-v1.yaml](openapi/sales-v1.yaml) and
[examples/sales/novamotion-ship-complete-v1.json](examples/sales/novamotion-ship-complete-v1.json).

The body carries a caller-generated command ID, the expected confirmed order revision and the exact
number of pieces. Sales reads the ship-complete term, product pin and outstanding quantity from its
own records.

- `202 pending` – intent and the Inventory command are committed together. An identical retry by the
  same actor returns `200` with the current state; a changed command returns `409 dispatch_conflict`.
- `409 order_changed` (stale revision), `409 dispatch_ineligible`, `409 ship_complete_required`
  (quantity is not the full outstanding quantity).
- `GET` returns `pending` or `shipped`; only `shipped` includes Inventory's `posting_id` and
  `posted_at`. A timeout or broker ack never means shipped.

## Messages

| Message | Subject | Stream |
|---|---|---|
| [Ship-complete command](schemas/nats-inventory-dispatch-ship-complete-v1.json) (Sales → Inventory) | `v1.business.<tenant>.inventory.command.dispatch.ship-complete.v1` | `ERP4US_BUSINESS_COMMANDS_V1` |
| [Stock posted](schemas/nats-inventory-dispatch-stock-posted-v1.json) (Inventory → Sales) | `v1.business.<tenant>.inventory.event.dispatch.stock-posted.v1` | `ERP4US_BUSINESS_EVENTS_V1` |

Envelope and headers follow [nats-messaging](../docs/specifications/nats-messaging.md); bodies are
at most 7 KiB, quantities are whole `EA` from 1 to 1000. Both sides publish from the outbox.

## Rules

- Inventory posts only if the line's current hold equals the full requested quantity and is backed
  by physical stock. Free stock, expected receipts and other lines' holds never count. Posting
  reduces on-hand, clears the hold and writes the ledger movement, dedup record and result outbox
  in one transaction. A short hold is a denial, not a wait.
- The result's `causationId` is the command's message ID. Sales verifies source, scope, dispatch
  tuple and actor before recording `shipped` with its inbox entry.
- Both owners deduplicate by message ID and by dispatch business key; replays change nothing.
- `shipped` records the stock posting, not delivery to the customer.
