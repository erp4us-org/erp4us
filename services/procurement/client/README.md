# erp4us-procurement

HTTP client for Procurement reads (purchase order directory, issued batches, receipt source,
expected supply, receipt status) and the supplier date confirmation flow (preview, then apply).

```rust
use erp4us_procurement::{Client, Request, Response, Scope};

// `send` is your adapter: configured Procurement origin, verified bearer, scope headers.
let mut client = Client::new(scope, |scope: Scope, request: Request| -> Result<Response, MyError> {
    adapter.send(scope, request)
});
let batch = client.issued_batch(plan_id)?;
```

`AsyncClient` offers `receipt_source`, `preview_supplier_confirmation` and
`apply_supplier_confirmation` over an `AsyncScopedTransport`.

No feature flags.

## Behavior

- Responses are size-checked before parsing: `RECEIPT_SOURCE_MAX_BYTES` (16 KiB),
  `PURCHASE_READ_MAX_BYTES` (512 KiB), `CONFIRMATION_MAX_REPLY_BYTES` for confirmation replies.
  The adapter must also cap bytes while collecting and set a total deadline.
- Echoed plan and line IDs are checked; a mismatch is `ReadError::InvalidResponse`. Quantities and
  prices stay decimal strings, never floats. Historic `null` order numbers are kept.
- Directory continuation tokens are bound to the initial filters and scope.
- Confirmation responses require `application/json` and `Cache-Control: no-store`. Apply returns
  `ConfirmationOutcome::Created` or `Replayed`; nothing is retried automatically.
- Scope headers grant nothing; Procurement authorizes every call.
