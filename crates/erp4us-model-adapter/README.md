# Optional model adapter

This backend-private Rust library implements the first slice of
[#236](https://github.com/erp4us-org/erp4us/issues/236), following the maintainer
direction in [#235](https://github.com/erp4us-org/erp4us/issues/235). Registry and
Agent Gateway are logical capabilities in the
[architecture baseline](../../docs/architecture/baseline.md). There is no
separately deployed Agent Gateway. The
[workspace intent pilot](../../docs/development/workspace-intent-pilot.md)
hosts one opt-in server-side caller in the existing Registry process. The
library has no deployment or SDK surface. AI is off by default.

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
  ceiling. Aggregate quotas, money budgets and concurrency belong to the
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
profile. Usage must include both integer `prompt_tokens` and
`completion_tokens` for HTTPS. With loopback HTTP, missing or null usage
stays unknown.

- Trusted host code constructs the immutable profile with a local profile
  ID, upstream model alias and verified input token bound. Plain HTTP uses a
  literal loopback socket (nonzero port) and optional bearer header. HTTPS
  requires a pinned IP, DNS origin, CA trust anchor and bearer header; TLS
  validates the certificate chain and hostname. A model request supplies
  only text and its call budget. Connections use the literal address directly,
  with no DNS, proxy, redirects or retries. Raw transport errors, credentials
  and provider error bodies are never exposed in adapter errors or logs.
- Before sending, the call budget must cover the endpoint's verified maximum
  accepted input tokens, including chat templates and other endpoint-added
  tokens. The adapter has no tokenizer or remote preflight. If that upper bound
  cannot be verified or does not fit the call budget, do not use the profile.
  The operator must also verify that the endpoint actually honors
  `max_completion_tokens`, including hidden completion tokens. JSON compatibility
  is insufficient. Reported usage above either bound is rejected. The internal
  `UsageOutsideBounds` error carries only token counts so the caller can account
  for the overage; after-the-fact usage cannot enforce the upstream work limit.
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

The transport proofs use only synthetic loopback fixtures. The adapter's caller
supplies trusted configuration and secret material; see the
[Registry operator contract](../../docs/development/workspace-intent-pilot.md#trusted-https-opt-in-314).
HTTPS uses the already locked `tokio-rustls` with the workspace's ring backend;
the change adds no transitive packages or versions. There is no public adapter
contract or migration.

## Chat, JSON mode and embeddings (#516)

The same `OpenAiProvider` serves the Registry assistant:

- `ModelRequest::Chat { system, user }` sends one system and one user message to
  `POST /v1/chat/completions`. The prompt byte ceiling and the verified input
  token bound apply to both.
- `with_json_mode` on a profile adds `response_format: {"type":"json_object"}`
  for compatible endpoints (LiteLLM, vLLM, hosted OpenAI-compatible APIs).
  Callers must still validate the returned JSON.
- A message with `tool_calls: null` or an empty `tool_calls`/`function_call`
  list (sent by LiteLLM and vLLM when no tool was called) is accepted as plain
  text; any non-empty tool call, `function_call` or refusal is still rejected.
  The adapter has no retry or fallback: a proxy that retries or falls back must be
  priced by the caller at its most expensive model, and the caller (the Registry
  `Metered` wrapper) owns the money budget.
- `OpenAiProvider::into_embedding(dimensions)` makes an embedding provider, and
  `ModelRequest::Embed` sends `POST /v1/embeddings` for one input with the
  configured model. The adapter validates that the response has one finite
  vector of the profile's declared dimension and consistent usage, and never
  exposes provider bodies. It stores and searches nothing: an owner-side index
  and tenant/authorization filtering are required before semantic retrieval is
  exposed.
- The explicit fake provider also answers `Chat` deterministically.

Tests use the fake and loopback HTTP fixtures only: `cargo test -p
erp4us-model-adapter --locked`.

## Follow-up slices

1. The workspace pilot binds the fast text profile to verified scope and
   explicit egress policy. Actual gateway deployment and any model upstream
   require separate qualification. Reuse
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
