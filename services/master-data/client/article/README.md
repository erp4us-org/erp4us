# erp4us-article-catalog

Client and wire types for Master Data Article HTTP v1: browse, search, classified search and facets,
detail, register and rename, plus article management (lifecycle, policy, history), substitutions and
images. With `hyper-transport` it adds an async read client and the Registry Workspace Article
goal client.

```rust
use erp4us_article_catalog::{Browse, BrowseOptions, Client, Request, Response, Scope};

let mut client = Client::new(scope, |scope: Scope, request: Request| -> Result<Response, MyError> {
    adapter.send(scope, request) // trusted origin, verified bearer, scope.headers(), request.opt_in_headers()
});
let mut browse = Browse::new(BrowseOptions { limit: Some(25), ..Default::default() })?;
loop {
    let page = client.browse(&browse)?;
    show(&page.page);
    match page.next { Some(next) => browse = next, None => break }
}
```

Examples: `catalog_workflow.rs`, `classified_search.rs`, `pim_workflow.rs`,
`workspace_article_probe.rs` (needs `hyper-transport`).

## Features

- `hyper-transport`: `AsyncClient` (`find_by_sku`, `detail`, unclassified `catalog`) over an
  `erp4us-owner-http` `Peer`, and `workspace::Client` (`search`, `article_evidence_preview`).

## Behavior

- Continuations from the typed client are bound to its scope, query, filters and sort; pages are
  live reads with no cross-page snapshot. Decode page types only for HTTP 200.
- `OwnerError::from_status` separates `400`, `403`, `422` and `503`. An unavailable owner is never
  an empty catalog.
- Writes: `WriteError::NotSent` is local, `Rejected` is an explicit owner rejection, `Uncertain`
  (lost or invalid acknowledgement) means read back (`detail`, `find_by_sku`) before writing again.
  No retries. Mutations carry the revision of the snapshot they were built from.
- Async reads require `application/json` and `Cache-Control: no-store` and cap bodies (4 KiB for
  detail, up to 320 KiB for catalog pages; facets use `FACETS_MAX_BYTES`).
