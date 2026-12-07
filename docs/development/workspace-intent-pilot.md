# Optional server-side workspace intent pilot

Candidate for [#290](https://github.com/erp4us-org/erp4us/issues/290), under
[#235](https://github.com/erp4us-org/erp4us/issues/235) and
[#85](https://github.com/erp4us-org/erp4us/issues/85). An authorized workspace
user can ask for an exact Article lookup or which persisted catalog balances
are below a threshold in a selected warehouse. “Which items should I reorder?”
is a different decision and returns clarification. A service-only organization
can look up Articles without selecting a warehouse.

## Deployment contract

The Agent Gateway read-only pilot is hosted by the existing Registry process.
There is no new service, database, broker permission or default Compose route.
Without `ERP4US_WORKSPACE_INTENT_CONFIG` the router is absent. Set that variable
to the path of a read-only operator JSON file to mount the pilot. The two
required owner targets are literal, nonzero loopback sockets for the existing
Master Data and Inventory APIs in the Registry network namespace. The original
bearer is sent only to these operator-trusted owners. Do not mount this route
behind an untrusted proxy or expose owner or model sockets.

Minimal configuration (synthetic addresses):

```json
{
  "master_data": "127.0.0.1:8080",
  "inventory": "127.0.0.1:8081"
}
```

To opt one verified tenant/organization into model assistance, add `model`:

```json
{
  "scope": {
    "tenant": "ddcae139-c1e8-47d2-8b48-349cb6f30ce5",
    "organization": "3e793fb5-75a7-45f6-8f66-45a58fcec674"
  },
  "egress": "loopback_no_upstream",
  "calls_per_minute": 12,
  "routes": {"fast": "local-intent"},
  "profiles": {
    "local-intent": {
      "capability": "text",
      "openai": {
        "endpoint": "127.0.0.1:18888",
        "model": "synthetic-intent",
        "max_input_tokens": 1024
      }
    }
  }
}
```

Role names are provider-neutral. `fast`, `assistant` and `reasoning` require
`text`; `embedding` requires `embedding`. Profiles with `structured_proposal`
do not satisfy text routes. The pilot invokes only `fast`. Unrouted `fast`
means deterministic fallback. A configured route to a missing profile, an
incompatible capability, or an active fast profile without a valid local
adapter leaves deterministic routing available and disables model calls.
Invalid JSON or invalid owner sockets are startup errors. Other roles are optional metadata;
they never connect or provide fallback. Embedding transport, dimensions and
index compatibility/reindexing remain incremental work under #235/#85.

Only the selected fast adapter may load its optional `secret_file` from a
read-only, absolute server-side mount (one bearer token, up to 4096 bytes;
terminal newline permitted). No other application secrets, credentials,
verified IDs, warehouse selector, owner data or record evidence go to the
model. The JSON-quoted question can itself contain sensitive text; use
synthetic inputs in this pilot. The operator must prevent the local model
endpoint from forwarding, logging or retaining questions, keep it in the same
approved data location, and verify its template-inclusive input maximum and
enforcement of the 128 completion-token ceiling. `loopback_no_upstream` is the
only accepted policy. The client enforces the literal loopback socket; host
egress controls must enforce the local provider's no-forwarding policy. A
remote endpoint, LiteLLM forwarding, TLS design, or paid model needs separate
review and approval.

One process-wide nonqueueing model slot and a shared 1–60 calls per 60-second
window apply to all actors in the single opted-in scope. Each admission charges
one call at its worst-case reservation of 2048 input and 128 output tokens;
thus the window bounds are `calls_per_minute ×` each ceiling regardless of
reported usage, failure or cancellation. Windows start at first admission and
reset on expiry/restart; do not multiply replicas and call this a shared
deployment quota. At most four gateway requests run concurrently. No retries,
failover, probes that generate, or monetary cost estimate.

## Draft internal HTTP interface

`POST /v1/workspace/goals` evaluates a read-only query; POST keeps free text out
of a URL. Send bearer auth and the existing `X-Erp4us-Tenant` and
`X-Erp4us-Organization` selectors, with JSON
`{"text":"Which items have fewer than 10 pieces in stock?","warehouse_id":"<uuid>","allow_model":false}`.
The question is required, at most 320 UTF-8 bytes, with no control characters.
`warehouse_id` is optional and must be a non-nil canonical UUID when supplied.
It is a user selection validated at the Inventory owner, never suggested by
the model. Use the separate selector rather than naming a warehouse in the
question. `allow_model` defaults to false. Scope is never accepted in JSON.
The gateway permits processing only with at least one of the existing scoped
read grants. Only the authorized candidate catalog entry is offered to the
model, and the selected function is checked again before the owner call.

Deterministic exact filters take precedence, including `Find article with
SKU A-123`, `Finde Artikel mit Bezeichnung Endplatte`, and the documented
DE/EN threshold forms. Stock is strictly less than 1–1,000,000 whole pieces
(`EA`). The model can classify a bounded paraphrase into exact SKU lookup or a
stock observation; parameters must also occur unambiguously in the input.
Choose an exact Article name explicitly using deterministic syntax. Unknown
instructions, known write/reorder requests and ambiguous values cannot
dispatch operations outside the fixed read catalog.

Responses have `Cache-Control: no-store`. HTTP 200 has a `kind`:

- `answer`: `source` (`deterministic` or `model`), `evidence` (relative owner
  GET path and filters), and `data` (the unchanged documented owner success
  representation). An empty list remains an owner answer.
- `no_match`: `source` and `evidence` for an exact SKU lookup with no scoped
  match. `no_stock_evidence` means the Inventory owner reported no persisted
  evidence for the selected warehouse; it does not mean zero stock.
- `clarification` with `reason`: `unsupported`, `reorder`, `article_filter`,
  `threshold`, `warehouse`, `model_disabled`, `model_unavailable`,
  `model_timed_out`, `model_budget`, or `model_invalid`. Use the classic lookup
  or supported exact syntax if assistance is disabled or fails.

Invalid bodies/selectors return 400 (oversize bodies 413, wrong content type
415); a missing/invalid identity returns 401; missing grants or an unauthorized
warehouse return 403. The owner still verifies the original bearer and both
scope selectors on every GET. Overload is 429, body timeout is 408, and owner
outage or unsupported/inconsistent evidence is 503 (owner candidate overflow
remains 422). The model deadline is 2 seconds and the owner read deadline is
6 seconds. Dropped requests release local model and owner work; cancellation
does not launch a fallback read or prove upstream work stopped.

`GET /v1/admin/workspace-model-health` requires `platform.health.read`.
It reports the fast route's configuration state (`disabled`, `unrouted`,
`misconfigured`, `configured`) and `last_observation` (`responded`, `unavailable`, `timed_out`,
`rejected`, or `null` before any completed attempt). An observation is not a
readiness guarantee or evidence that a proposal was valid. `configuration_error`
is a fixed configuration category or `null`. The report does not expose profile
names, endpoints, secrets, question text or usage details.

Disable model assistance by removing `model` and recreating Registry; remove
`ERP4US_WORKSPACE_INTENT_CONFIG` to remove both pilot routes. No data migration.
Coordinate future client adoption with the AI-off clarification work in
[UI #72](https://github.com/erp4us-org/erp4us-ui/issues/72) and profile
administration in [#191](https://github.com/erp4us-org/erp4us/issues/191).
Coordinate optional deployment wiring and isolated proof with
[Platform #2](https://github.com/erp4us-org/erp4us-platform/issues/2) and
[Platform #72](https://github.com/erp4us-org/erp4us-platform/issues/72).
[#158](https://github.com/erp4us-org/erp4us/issues/158) owns broader demo budgets.

## Synthetic verification

See the [Registry runtime candidate](registry-runtime-candidate.md) for the
isolated container proof and exact image evidence.

On a disposable runner with the pinned Rust toolchain, Docker and OpenSSL,
build `registry`, `master-data` and `inventory` with `cargo build --locked`.
Install `tests/integration/requirements-observer.txt` in the observer test
environment and run `python tests/integration/workspace_intent.py`. It starts
the three binaries, a disposable MongoDB replica set and a fixture model bound
to loopback. `cargo test --locked -p registry -p erp4us-model-adapter` covers
typed proposal rejection, capability and quota boundaries, timeout and
cancellation.
