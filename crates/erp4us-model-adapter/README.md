# Optional model adapter

This backend-private Rust library implements the first slice of
[#236](https://github.com/erp4us-org/erp4us/issues/236), following the maintainer
direction in [#235](https://github.com/erp4us-org/erp4us/issues/235). Registry and
Agent Gateway are logical capabilities in the
[architecture baseline](../../docs/architecture/baseline.md). There is no
Registry or Agent Gateway runtime in the baseline checkout. The library has no
runtime caller, deployment, network access, configuration file, or SDK surface.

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
  initiate fallback. Unsupported capabilities, budget violations, invalid input
  and malformed results remain errors. No call is retried or routed to a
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
This addition requires no API, data or configuration migration; rollback
removes the unused workspace member.

## Follow-up slices

1. Add one OpenAI-compatible HTTP adapter with synthetic local endpoint tests.
   Introduce opt-in server-side profiles and task routing where the platform
   capability is hosted. Restrict destinations to operator-approved endpoints
   and enforce verified tenant/organization policy, egress and data residency,
   server-side secret references, redacted errors, request/response bounds and
   token enforcement. Reject calls when budgets cannot be enforced. Reuse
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
