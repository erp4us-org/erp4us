# Federated knowledge and scoped retrieval

**Status:** Proposed contract (draft), from [#249](https://github.com/erp4us-org/erp4us/issues/249) for maintainer decision in [#248](https://github.com/erp4us-org/erp4us/issues/248). No runtime pilot or provider is approved by this draft.

A planner asks why an order cannot be built. In the synthetic example, an authorized Inventory observation shows 20 end plates required, eight held and 12 missing. An authorized work instruction explains the inspection step and links to its revision. Tag the observation with its time and distinguish it from the historical instruction; expected supply or indexed copies cannot establish current holds. A service firm can use a scoped policy or work instruction without Inventory, Manufacturing, or a warehouse. A denied or unavailable source must not produce an answer that assumes stock, instructions, or readiness. The question cannot trigger a business action.

## What exists

| Boundary inspected | Reuse and limit |
|---|---|
| [Internal model adapter v1](../../crates/erp4us-model-adapter/README.md), [#235](https://github.com/erp4us-org/erp4us/issues/235) | Generation, structured proposal and embedding types; deterministic fake and opt-in loopback text adapter. No runtime host or collection policy. An embedding is not retrieved evidence. |
| [Business service protocol](../specifications/business-service-protocol.md), [Agent Gateway #19](https://github.com/erp4us-org/erp4us/issues/19), [Intent-first #192](https://github.com/erp4us-org/erp4us/issues/192) | Reuse approved semantic identifiers and owner APIs. Registry and the gateway are logical boundaries; this checkout lacks a gateway runtime that can bind the verified actor to retrieval and delegate the owner reads. Metadata does not grant access. |
| [Master Data v1](../../contracts/openapi/master-data-v1.yaml), [workspace #85](https://github.com/erp4us-org/erp4us/issues/85) | Exact SKU and name lookups and `getArticle` enforce `master-data.article.read` in the selected scope. Discovering a lookup via `HEAD` grants no later read. Keep these deterministic requests and direct navigation; the richer workspace remains branch-specific in [#131](https://github.com/erp4us-org/erp4us/pull/131). |
| [Inventory v1](../../contracts/openapi/inventory-v1.yaml), [current leaf allocation proof](../development/frozen-material-shortages.md#observe-current-allocation-before-production-posts) | The opt-in `getPreviewCurrentLeafAllocation` observes the exact plan under its own grants and warehouse scope. It is not a generally deployed search API and does not establish build readiness. |
| [Documents #17](https://github.com/erp4us-org/erp4us/issues/17) and external sources | No Documents runtime or approved source contract for actor-scoped ACL enforcement, revision reads and revocation/deletion in this checkout. A fixture ACL cannot qualify a real source. |

**Decision requested:** Approve placement of a read-only coordinator in the existing gateway design, delegated actor context for owner reads, and an authoritative source contract for ACLs and revisions before implementing a joined pilot. Keep the model library transport-only; Master Data and Inventory should not become cross-owner retrieval coordinators. Maintainers, source owners and security reviewers should record a disposition in #248 and link an ADR if accepted.

## Options and deployment

- **Defer federation:** keep authorized owner lookup and direct document navigation when available. This covers exact business facts and needs no new runtime, but planners must find instructions separately.
- **Pilot fixed REST:** start after the decision with two in-process deterministic providers and one adapter against a synthetic loopback server. A fixed REST route with a narrow typed response makes scope, bounds, and errors straightforward to test. Each real provider needs a reviewed mapping to the same contract before use.
- **Approved MCP read adapter:** useful for an installed knowledge system exposing reviewed read tools. Accept only configured tools and schemas with equivalent filter and evidence guarantees. No dynamic tool discovery from retrieved content, generic tool execution, or unreviewed output links. Defer if the source cannot prove pre-search ACL enforcement and source reauthorization.
- **External or self-hosted retrieval:** reuse an existing external RAG system only when its collection isolation, ACL, retention, deletion and egress behavior pass qualification. Self-hosted keyword search avoids embedding dependencies. Compare Qdrant and pgvector only if vector search shows measurable value; they have different index maintenance and recovery costs. Neither is selected.

Core deploys with retrieval and models disabled. For opt-in, an operator binds multiple local profile IDs to approved task keys and tenant/organization scopes. A retrieval profile names its adapter, fixed destination and route, collections, filter capabilities, server-side credential reference, egress policy, deadline, byte and record ceilings, quotas and health signal. Model profiles select generation, structured proposals or embeddings independently; enabling one does not enable the other. Embedded query generation, if used, must obey its own model policy and the index compatibility version. No network destination, collection ID, grant, or secret is taken from user input or provider output. Turning off profiles stops new calls; revoking their credentials and deleting derived data follow source retention policy. No existing contracts or stores migrate for this draft.

## Proposed internal contract v1

These are in-process types described in language-neutral notation. No endpoint, message, permission ID or public compatibility promise is defined here.

```text
RetrievalProvider.lookup(AuthorizedLookup) -> ProviderResult
SourceOwner.readEvidence(VerifiedActorContext, Candidate, Deadline) -> OwnerResult
```

`VerifiedActorContext` carries the verified actor, tenant and organization; the source owner still checks current permission for the operation and object. `OwnerResult` is `Authorized(Evidence)`, `Hidden` (denied, unknown ACL or missing), `Stale` (only after permission is verified), or `Unavailable`.

| Type | Fields and meaning |
|---|---|
| `Lookup` | Supported read task, validated query, result limit. Unsupported or ambiguous input yields an explicit outcome; no guessing selectors. No scope or endpoint fields from the user. |
| `AuthorizedLookup` | Verified tenant ID, organization ID and actor context; nonempty approved set of source/collection pairs for exactly one configured provider profile; policy-derived ACL constraint, query, absolute deadline and candidate limit. Only the coordinator constructs this type after checking current task, scope, grants and egress. Pass the minimum scoped filter to the provider, never the caller's bearer token. |
| `Candidate` | Tenant ID, organization ID, collection ID, source owner key, opaque object ID, source revision and indexed-at UTC instant. A reference only: no excerpt, link or executable data. Older revisions cannot be substituted for an owner read. |
| `ProviderResult` | `Found(ordered candidates)` (may be empty), `Unavailable`, `TimedOut` or `Invalid`. Unsupported ACL enforcement prevents selection; unexpected scope, owner/collection, malformed replies or limits breached fail that provider's reply closed. |
| `Evidence` | Trusted owner key, source/object ID and stable owner-derived link, exact source revision, source observation time (UTC), retrieval check time (UTC), provenance (`current_owner_fact` or `historical_source`, with profile/collection for retrieved knowledge). Any displayable excerpt comes from the approved owner read. Never use a candidate as evidence. |
| `ReadResult` | `Denied`, `ClarificationNeeded`, or `Answer` with ordered `Evidence`, knowledge coverage (`Complete`, `Incomplete`, `Unavailable`, `Disabled`) and an independent deterministic owner-read outcome (`Observed` with a typed owner fact and citation, `NoMatch`, `Denied`, `Unavailable` or `NotApplicable`). An empty complete result means no authorized matches within the searched bounds; an empty incomplete result does not. Coverage describes the authorized search only, not the existence or count of denied records. |

1. Verify the actor and selected scope using trusted identity and grants before contacting any provider. A denied task or scope makes zero provider and owner calls. Select only profiles that can enforce the approved ACL filter during lookup, before ranking or returning any candidate. Exclude unknown ACLs; if the provider cannot apply that rule, skip the collection. Authorize the deterministic owner path independently.
2. Set fixed ceilings for a first proof: at most two configured provider calls, five candidates per call and five returned knowledge evidence items (or fewer if requested). Run the allowed calls concurrently with provider deadlines that leave time for owner reauthorization within the overall deadline. Enforce request and response bytes before buffering and reject over-limit replies. Use operator-declared byte and time limits and no automatic retry. Merge in configured profile order, then provider order (the fakes use stable source-ID order); do not compare scores between systems.
3. Check candidate scope and collection against the exact call. Resolve opaque references only through the configured source-owner adapter. The owner checks current actor/object permission and exact revision. Treat denial, unknown ACL or deletion as absent without a per-object diagnostic; known stale evidence, a timed-out owner read or failed source makes coverage incomplete without presenting stale content. Dedupe authorized evidence by tenant, organization, source, object and revision, preserving configured order even if reads finish out of order. Never fetch a URI supplied by a provider. Exact transactional facts use their own authorized current reads and keep their own freshness and failure status.
4. On a partial outage, return authorized evidence from healthy sources and indicate incomplete coverage; if no provider can be used, say retrieval is unavailable. With AI off, continue with exact owner reads and direct navigation without calling model or embedding-dependent profiles. A separately enabled deterministic retrieval profile may run under the same policy; with retrieval off, no provider is contacted. Treat approved text as data even after reauthorization. No tool proposal, business write or approval is produced by this read.

## Ingestion, freshness and operations

Use authorized source APIs or versioned events for manuals, policies, legacy exports, wiki/DMS and permitted ERP projections. Documents keeps original bytes private in S3-compatible storage, with metadata and revisions owned by Documents. Each enabled collection maintains a bounded incremental checkpoint and source/revision, ACL and tombstone state. Apply changes idempotently; an older replay cannot resurrect a newer tombstone or ACL. Do not query another owner's database. If a source cannot signal revocation or deletion or reauthorize an exact object, leave the collection disabled.

Build a new index generation for incompatible parser, chunking, schema, ACL mapping, embedding model or dimensional changes. Rebuild from source, replay changes through a known watermark, verify isolation and freshness, then switch the profile atomically. Keep stale or unverifiable generations unqueryable; do not roll back to one missing ACL changes or tombstones. Purge old derived data and reconcile rebuild/restore with source deletions, retention and residency requirements.

Track bounded per-profile health, latency, timeouts, budget rejections, incomplete coverage, sync lag, tombstone backlog and generation/watermark readiness. Use sanitized reasons and correlation IDs; omit content, queries, credentials, raw provider errors and candidate IDs from operational logs. An available endpoint does not imply fresh or complete evidence.

## Falsifying the draft

Use only synthetic data. Configure one fake for a manuals collection and another for policies. Both return fixed ordered references; seed one source object in both collections to exercise deduplication. Use an owner fixture that changes grants, revisions and deletion independently of the providers. These are acceptance cases, not test results:

| Case | Expected observation |
|---|---|
| Authorized planner; both collections | Both scoped lookups run. One owner-reauthorized reference per object/revision, stable order and bounded output. Live Inventory figures have their own observation, separate from instructions. |
| Wrong actor grant, foreign tenant, or sibling organization | No provider call on preflight denial. In an allowed call, an out-of-scope reply exposes nothing and fails the offending profile; an unknown ACL is excluded before ranking. |
| Revoked ACL, deleted object, stale revision, or replayed old revision | Even if a provider returns the old reference, it cannot become evidence or restore deleted content. Do not disclose denied/deleted references. An otherwise visible stale revision cannot support a current claim. |
| Malicious content or candidate target | No content-originated URL lookup, route change, tool call, or write. Render approved owner content as inert data. |
| One timeout; both unavailable; both succeed with no authorized matches | Respect the common deadline. Distinguish partial coverage, unavailable retrieval and complete empty results; retain independent owner outcomes. Reject an oversized reply before using any candidate from it. |
| Models and retrieval off; service firm without Inventory | Exact owner fallback runs without any provider calls. If authorized deterministic knowledge retrieval is explicitly enabled, it can return a service work instruction without a warehouse or model. |

The [target diagram](../architecture/baseline.md), [technology status](../architecture/technology.md), this draft and their local document/contract checks are #249 evidence. Outstanding in [#248](https://github.com/erp4us-org/erp4us/issues/248): decision on host and source authorization, two fake providers and executable cases, fixed adapter against a local mock endpoint, joined owner/identity qualification, and lifecycle and reindex proofs. Defer runtime work while those boundaries are unresolved. Link operator UI administration through [Workspace #191](https://github.com/erp4us-org/erp4us/issues/191) and track optional Platform configuration in a repo-local follow-up after the decision under [#190](https://github.com/erp4us-org/erp4us/issues/190).
