# Sales order numbers and directory

A Sales reader can enter `SO-00000042` in the [Sales order directory](openapi/sales-v1.yaml) to recover the matching order and its frozen customer and line snapshots. A customer code, customer ID, or line SKU searches the snapshots without consulting any upstream service. For example, an unnumbered legacy order can still be found by customer code or its technical order UUID.

Sales assigns `SO-00000001`, `SO-00000002`, and so on when it commits confirmation. Each verified tenant and issuing organization has its own Sales order series. The decimal sequence is padded to at least eight digits, grows as needed, and does not reset or recycle. Gaps are allowed; this is neither an invoice nor a fiscal series. A number is immutable once committed. The technical UUID remains the identity used by existing HTTP commands and events. Confirmation returns the number in `Sales-Order-Number`, including on an exact replay. The existing JSON bodies retain their shape.

Drafts have no final number. Orders already confirmed before the change remain unnumbered, including on confirmation replay. There is no historical backfill. Pre-existing drafts receive a number on their first successful confirmation with the new service. The directory explicitly returns `order_number: null` for the first two cases.

The upgrade adds indexes and a Sales-owned counter collection. Confirmation requires a MongoDB replica set; the counter increment, confirmation and outbox entry commit together. If the result is uncertain, repeat the exact confirmation command. Preserve the counter collection with orders and the outbox in a consistent backup and restore. Dropping or restoring it separately is unsupported.

An older binary can read the stored orders and continue relaying their outbox records. A rollback must stop new confirmations if numbering is to remain continuous: the older binary confirms without numbering, and those confirmations stay unnumbered on re-upgrade. Preserve the added fields, indexes and counters during rollback.
