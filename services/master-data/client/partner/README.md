# erp4us-partner-catalog

Client for the Master Data partner catalog (HTTP v1): browse, detail, register and edit customers
and suppliers. Transport-agnostic: you pass a blocking exchange function.

```rust
use erp4us_partner_catalog::{Browse, BrowseOptions, Client, Request, Response, Role, Scope};

let mut client = Client::new(scope, |scope: Scope, request: Request| -> Result<Response, MyError> {
    adapter.send(scope, request) // bearer, scope headers, JSON body, deadline, size cap
});
let mut browse = Browse::new(BrowseOptions { role: Some(Role::Supplier), ..Default::default() })?;
loop {
    let page = client.browse(&browse)?;
    show(&page.items);
    match page.next { Some(next) => browse = next, None => break }
}
```

| Operation | Owner route |
|---|---|
| `browse` | `GET /v1/partners` |
| `detail` | `GET /v1/partners/{id}` |
| `register` | `POST /v1/partners:register` |
| `edit` (`Edit::Details`, `Edit::Addresses`, `Edit::AssignRole`) | `POST /v1/partners/{id}/...` |

No feature flags.

## Behavior

- Local `ValidationError` checks only request shape; Master Data decides business outcomes.
- A continuation is bound to its scope; using it with another scope is `ClientError::ScopeMismatch`.
  Pages are live reads.
- Owner statuses map to `ClientError::Owner` (permission, not found, conflict, invalid,
  unavailable). Edits carry the record revision; after a 409 or an uncertain write, read back
  instead of retrying with a newer revision.
