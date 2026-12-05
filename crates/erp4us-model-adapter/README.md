# Optional model adapter

This backend-private Rust library implements the first slice of
[#236](https://github.com/erp4us-org/erp4us/issues/236), following the maintainer
direction in [#235](https://github.com/erp4us-org/erp4us/issues/235). Registry and
Agent Gateway are logical capabilities in the
[architecture baseline](../../docs/architecture/baseline.md). There is no
Registry or Agent Gateway runtime in the baseline checkout. The library has no
runtime caller, deployment, configuration file, or SDK surface. AI is off by
default; tests select the fake or explicitly enable the HTTP adapter.

## Internal v1 contract

- One provider instance describes one configured model profile: a local ID,
  generation and structured-proposal support, and optional embedding dimensions.
  The caller will select the profile before making a call. A request returns
  only the matching result type; embeddings must be finite and match the
  advertised dimension.
- The caller supplies per-call byte and token ceilings, an absolute monotonic
  deadline, and a cancellation future. Byte limits count UTF-8 input (including
  the operation name), text/JSON output, or four bytes per embedding component.
  Providers must bound work and buffers before returning; the wrapper also checks
  returned size and any actual reported input/output counts. A zero token ceiling
  allows no tokens, including when a provider does not know how to enforce that
  ceiling. Aggregate quotas, money budgets and concurrency belong to the future
  caller, not this per-call gate. Unknown usage stays absent. v1 makes no cost
  claim, even when token counts are known.
- The default is disabled. Disabled, unavailable and timed-out calls request the
  caller's existing deterministic read path or manual workflow, with a reason
  and no fabricated result. Cancellation abandons the request and does not
  initiate fallback. Refusals, unsupported capabilities, budget violations,
  invalid input and malformed results remain errors. No call is retried or routed to a
  second provider. Dropping a pending request releases local work; it does not
  prove a future remote provider stopped processing or billing.
- A proposal must be a JSON object with the one operation selected by the
  caller and an `arguments` object. The decoded proposal is untrusted data.
  The caller must validate the arguments against the approved operation schema.
  Owner-side identity, scope, revision, invariants, idempotency and any
  exact-action approval remain mandatory before a separate command
  ([#19](https://github.com/erp4us-org/erp4us/issues/19)).
- The explicitly selected fake uses fixed synthetic output for all three
  capabilities and supports only the `fixture.review` proposal. Its embedding is
  a fixture, not a semantic search result. It reports no usage or cost and does
  not echo inputs.

`v1` names an in-process interface, not a published wire or storage format.
## OpenAI-compatible text generation

[#238](https://github.com/erp4us-org/erp4us/issues/238) adds an internal
`OpenAiProvider`. It makes one HTTP/1.1 `POST /v1/chat/completions` with the
configured model, one `user` message, `stream: false` and
`max_completion_tokens`. It accepts a single completed `assistant` text
choice. Structured proposals, tools, streaming and embeddings are outside this
profile. Missing or null usage stays unknown; non-null usage must include both
integer `prompt_tokens` and `completion_tokens`.

- Trusted host code must construct the immutable profile with a literal
  IPv4/IPv6 loopback socket address (nonzero port), local profile ID, upstream
  model name, verified input token bound and optional bearer header. A model
  request supplies only text and its call budget. Connections use the literal
  address directly, with no DNS, proxy, redirects or retries. Raw transport
  errors, credentials and provider error bodies are never exposed in adapter
  errors or logs.
- Before sending, the call budget must cover the endpoint's verified maximum
  accepted input tokens, including chat templates and other endpoint-added
  tokens. The adapter has no tokenizer or remote preflight. If that upper bound
  cannot be verified or does not fit the call budget, do not use the profile.
  The operator must also verify that the endpoint actually honors
  `max_completion_tokens`, including hidden completion tokens. JSON compatibility
  is insufficient. Reported usage above either bound is rejected, but
  after-the-fact usage cannot enforce the upstream work limit.
- The adapter enforces the v1 prompt and decoded text byte ceilings, separate
  HTTP body caps of 64 KiB for the encoded request and 256 KiB for the response,
  and a bounded HTTP header read buffer. The v1 absolute deadline and
  cancellation cover the transport; the transport also has a 30-second ceiling.
  Dropping the call closes the local connection.
- HTTP 408/504 and local timeouts request the deterministic timeout path;
  connection failures and other HTTP failures request the unavailable path.
  Redirects and invalid success responses are malformed results, a refusal or
  content filter is `Refused`, and a length-truncated result is `BudgetExceeded`.
  The adapter never returns a partial answer.

The HTTP proof uses only synthetic loopback fixtures. Plain HTTP is loopback-only
and requires a trusted local host and endpoint. No service reads endpoint
configuration or secrets. There is no public contract, migration or deployment
change; rollback reverts the crate addition to the v1 provider set.

## Follow-up slices

1. With explicit authorization, host opt-in server-side profiles and task routing.
   A compatible local endpoint or operator-managed LiteLLM gateway could serve
   the fixed loopback route only after verifying the model limits, upstream
   routes and data handling. Bind profiles to verified tenant/organization
   policy, egress and data residency controls and server-side secret references.
   Non-loopback transport would need a separate approved TLS and egress design.
   Reuse
   [#158](https://github.com/erp4us-org/erp4us/issues/158) for aggregate budget
   policy and expose known telemetry to
   [#191](https://github.com/erp4us-org/erp4us/issues/191) only through an
   authorized contract.
2. Pilot read-only retrieval for
   [#85](https://github.com/erp4us-org/erp4us/issues/85): filter by verified tenant,
   organization and grants before retrieval; reauthorize evidence through owner
   APIs. Keep evidence links and distinguish unknown, no matches and outages.
   Treat indexed text and outputs as untrusted. Keep exact deterministic search
   and manual navigation available, and define index compatibility/reindexing
   for embedding model or dimension changes before using a persistent index.

Local adapter tests: `cargo test -p erp4us-model-adapter --locked`.
