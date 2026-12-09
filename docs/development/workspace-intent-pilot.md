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
bearer is sent only to operator-trusted owners. The optional `procurement`
literal loopback socket enables the supplier quote capabilities below.
Do not mount this route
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
do not satisfy text routes. The pilot invokes only `fast`. `assistant` and
`reasoning` are optional metadata; they never connect, load a secret or
provide fallback. An embedding profile may declare its own provider model
ID and input limits for validation. No embedding profile is callable.

An unrouted `fast` leaves deterministic routing available. A missing profile,
incompatible capability or invalid active adapter disables model calls and
sets the platform health category. A malformed config document or invalid owner
sockets are startup errors. The model configuration and mounts are read at startup;
recreate Registry after changing them.

### Trusted HTTPS opt-in (#314)

To use an operator-managed OpenAI-compatible HTTPS gateway such as LiteLLM,
replace the `model` object with the following shape. Values below are examples;
the reserved address/name are unusable without a corresponding fixture.
No gateway, model alias, CA or credential is supplied by the distribution.

```json
{
  "scope": {
    "tenant": "ddcae139-c1e8-47d2-8b48-349cb6f30ce5",
    "organization": "3e793fb5-75a7-45f6-8f66-45a58fcec674"
  },
  "egress": "trusted_https",
  "calls_per_minute": 12,
  "routes": {
    "fast": "intent-text",
    "assistant": "assistant-text",
    "reasoning": "reasoning-text",
    "embedding": "retrieval-vectors"
  },
  "profiles": {
    "intent-text": {
      "capability": "text",
      "openai": {
        "endpoint": {
          "origin": "https://models.example.invalid:8443",
          "connect_ip": "192.0.2.10",
          "ca_file": "/run/erp4us/model-ca.der"
        },
        "model": "operator-intent-alias",
        "max_input_tokens": 1024,
        "secret_file": "/run/erp4us/model-token"
      }
    },
    "assistant-text": {"capability": "text"},
    "reasoning-text": {"capability": "text"},
    "retrieval-vectors": {"capability": "embedding"}
  }
}
```

For [#325](https://github.com/erp4us-org/erp4us/issues/325), an operator can
replace the metadata-only `retrieval-vectors` entry with this example. The
same endpoint and secret policy applies as for chat; Registry validates
operator files locally without opening a connection.

```json
{
  "capability": "embedding",
  "openai": {
    "endpoint": {
      "origin": "https://models.example.invalid:8443",
      "connect_ip": "192.0.2.10",
      "ca_file": "/run/erp4us/model-ca.der"
    },
    "model": "operator-vector-alias",
    "max_input_tokens": 512,
    "secret_file": "/run/erp4us/embedding-token"
  },
  "embedding": {
    "dimensions": 768,
    "max_batch_size": 8,
    "index_version": "vectors-v1",
    "index": {"model_id": "operator-vector-alias", "dimensions": 768, "index_version": "vectors-v1"}
  }
}
```

The embedding model ID must differ from the active chat model ID. Input
tokens use the existing adapter bound (1–2048); dimensions must fit the
adapter descriptor (1–65535), and batch size is 1–32 inputs. The declared index
must match the embedding model ID, dimensions and index version exactly.
Index versions are nonempty, case-sensitive identifiers of up to 128 ASCII
letters, digits, dots, underscores or hyphens. This compares operator metadata
only. Registry never connects to or creates an index, calls `/v1/embeddings`,
or forwards customer data for embedding. Changing model space or index
version requires a separately reviewed reindex plan before future retrieval.
The next adapter slice under [#235](https://github.com/erp4us-org/erp4us/issues/235)
must implement the embedding transport with separate execution policy,
bounded batches and response shape/dimension validation; retrieval remains
separate under [#248](https://github.com/erp4us-org/erp4us/issues/248).

- `origin` is `https://` plus a DNS hostname and optional port (default 443).
  No IP literal in the origin, path (including a trailing slash), userinfo,
  query or fragment. `connect_ip` is the approved literal IPv4/IPv6 address.
  Registry connects to that IP and origin port; the origin hostname is used
  for SNI, certificate verification and HTTP Host. Only
  `POST /v1/chat/completions` is available. No caller URL, redirect, proxy,
  DNS lookup, alternate address, retry or failover.
- `ca_file` is an absolute read-only server mount with one DER-encoded
  CA certificate (at most 16 KiB). TLS verifies the chain, validity and DNS
  name using that trust anchor only. Registry does not use OS CA roots or
  fetch additional CA certificates. Supply the intermediate chain at the
  gateway when applicable. Use a narrowly trusted CA for this gateway.
- `secret_file` is mandatory for HTTPS, optional for the HTTP loopback
  fixture. Use an absolute read-only server mount with one bearer token (up
  to 4096 bytes including an optional terminal newline); restrict it to the
  Registry identity. Use a gateway credential scoped to this alias and
  operation; do not put the value in JSON, Compose environment, UI or logs.
  No user bearer, verified IDs, warehouse selector, owner data or evidence is
  sent to the model. The JSON-quoted question itself leaves Registry; use
  synthetic inputs for this demonstrator.
- With `loopback_no_upstream` the endpoint must still be a literal nonzero
  loopback socket. With `trusted_https` it must be the object above. For remote
  routing, allowlist only the reviewed IP and TCP port in Registry's network
  policy while retaining required owner/datastore routes. Deny other model
  destinations and any forwarding from the gateway except separately
  approved upstreams. Verify address ownership and routing out of band;
  update IP pins and egress rules together on gateway address rotation. Do
  not open general DNS/Internet egress for Registry. TLS protects transport;
  enforce data location, retention and logging policy on the gateway and
  any separately approved upstream. No paid upstream is qualified here.
- Verify at the gateway that the template-inclusive input maximum equals or
  is below `max_input_tokens` (1–2048), that `max_completion_tokens: 128`
  is enforced including hidden completion tokens, and that reported
  `usage.prompt_tokens` and `usage.completion_tokens` are present and
  accurate. The HTTPS adapter rejects missing, malformed or over-limit usage;
  response checks cannot cap work already done. Bound gateway usage
  independently of Registry.

One process-wide nonqueueing model slot and a shared 1–60 calls per 60-second
window apply to all actors in the single opted-in scope. Each admission charges
one call at its worst-case reservation of 2048 input and 128 output tokens;
thus the window bounds are `calls_per_minute ×` each ceiling regardless of
reported usage, failure or cancellation. Windows start at first admission and
reset on expiry/restart; do not multiply replicas and call this a shared
deployment quota. At most four gateway requests run concurrently. No retries,
failover, probes that generate, or monetary cost estimate.
The Registry adapter prompt and generated text caps are 4096 and 512 UTF-8
bytes. The encoded HTTP request and HTTP response body caps are 64 and
256 KiB; the HTTP read buffer is capped at 16 KiB.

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
The gateway permits processing only with grants for at least one scoped
catalog entry. Only the authorized candidate is offered to the model, and the
selected function is checked again before the owner call.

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
  path, including any GET filters), and `data` (the unchanged documented owner success
  representation). An empty list remains an owner answer.
- `no_match`: `source` and `evidence` for an exact SKU lookup with no scoped
  match. `no_stock_evidence` means the Inventory owner reported no persisted
  evidence for the selected warehouse; it does not mean zero stock.
- `clarification` with `reason`: `unsupported`, `reorder`, `article_filter`,
  `threshold`, `warehouse`, `model_disabled`, `model_unavailable`,
  `model_timed_out`, `model_budget`, `model_invalid`, `quote_terms`, or
  `quote_unavailable`. Use the classic lookup or supported exact syntax if
  assistance is disabled or fails.

Invalid bodies/selectors return 400 (oversize bodies 413, wrong content type
415); a missing/invalid identity returns 401; missing grants or an unauthorized
warehouse return 403. The owner still verifies the original bearer and both
scope selectors on every request. Overload is 429, body timeout is 408, and owner
outage or unsupported/inconsistent evidence is 503 (owner candidate overflow
remains 422). The model deadline is 2 seconds and the owner read deadline is
6 seconds. Dropped requests release local model and owner work; cancellation
does not launch a fallback read or prove upstream work stopped.

### Literal Article search v1 (#388)

For the global search input (UI [#124](https://github.com/erp4us-org/erp4us-ui/issues/124)),
send a literal query to the same scoped endpoint, for example
`{"text":"Motro 48V","mode":"article_search_v1","allow_model":false}`.
This explicit mode admits only Article SKU and name, ignores `allow_model`,
and rejects warehouse, quote, and planned-line selections. Use up to 120
characters and eight normalized terms. Other mode values
return 400; omitting the mode preserves existing intent parsing and clarification.
Registry and [Master Data](../../contracts/openapi/master-data-v1.yaml) both
require `master-data.article.read` in the selected tenant and organization.
The owner receives the bearer and verified scope selectors via
`POST /v1/articles:search`; the query stays out of URLs and evidence paths.
Invalid literal queries return 422 and unavailable owner evidence returns 503.

An `answer` has source `deterministic`, evidence `/v1/articles:search`, and
the owner's `{matches, truncated}` body (up to 10 Article summaries through
Registry; Master Data accepts limits of 1–20). Use `id` for Article detail and
`sku`, `name`, and `revision` to present the record. A complete empty result
becomes `no_match`; an empty `answer` with `truncated: true` means the candidate
budget was exceeded and the user can narrow the query. No partner, stock, or
other records are searched in this mode. Queries perform no business writes.

The owner trims outer whitespace and ranks binary whole-field equality first,
then normalized whole-field equality, unordered token matches, prefixes of
at least two characters, and one-edit matches (insertion, deletion,
substitution, or adjacent transposition). Names use Unicode lowercase,
`ß` → `ss`, NFC normalization, and alphanumeric tokens; diacritics are retained. The whole SKU
also supports case-insensitive prefix/typo matching with its hyphens intact.
Typos are limited to terms of 4–32 characters containing letters. Every query
term must match the name to qualify there, and the weakest term determines
the rank. Ties use ascending binary SKU order. Candidates are rechecked
against the actual Article; sharing a search key alone cannot produce a hit.

### Customer and supplier lookup (#401)

Use `Find customer NovaMotion`, `Find supplier NM-SUP`, `Finde Kunde NovaMotion`,
or `Finde Lieferant NM-SUP` with no `mode` or warehouse selection. The Workspace
uses the scoped `master-data.partner.read` grant and forwards the original bearer
and verified scope to [Master Data](../../contracts/openapi/master-data-v1.yaml).
The selected role filters the owner's records. These goals never invoke a model.
Missing lookup text yields `partner_filter`.

The deterministic `answer` contains evidence `/v1/partners:search` and the
owner's `{matches, truncated}` for up to 10 summaries. A complete empty result
yields `no_match`; on truncation the user can refine the query. A direct browse
screen can POST `{query, role, limit}` to the same owner path with limit 1–20.
Use the returned `id` for the existing scoped partner detail route. Keep list
pagination on `GET /v1/partners`; no search text is added to URLs.

Master Data creates the search index and backfills derived keys on startup
before accepting traffic. Business data, revisions and existing v1 responses
stay unchanged. Upgrade the partner writers together with the reader: old
writers do not populate search keys. The previous binary can read and write
with the additional field and index in place; on re-upgrade the startup backfill
also covers records created during rollback.

The scoped MongoDB index supports separate binary and normalized exact lanes
and up to nine term lanes (eight query tokens plus a whole-SKU alternative).
Each lane reads at most 64 candidate summaries plus one overflow probe in
SKU order. Search never falls back to scanning the catalog, and the owner
has a five-second request deadline for database work and ranking. `truncated`
is set if any lane overflows or additional verified results exceed the
requested limit. A broad query in a large catalog can miss a good match
beyond a term lane's first 64 rows; exact whole-field matches have their own
budget. These are live reads with no total count or pagination.

The owner creates the versioned derived-key index and backfills missing keys
in batches before listening. The initial index build visits the collection;
subsequent starts use the indexed missing-key check. Registration and rename
update keys atomically with the record. An interrupted backfill resumes from
missing keys without changing Article revisions or emitting events. Stop old
Master Data writers before upgrading: older binaries can read the records,
but their renames do not maintain the keys. After a rollback that allowed old
writes, stop writers and have the Master Data operator unset `search_keys_v1`
on `master_data.articles` before restarting the new binary to rebuild the
derived keys from current records.

### Saved supplier quotes for a planned purchase line (#385)

Ask `Show saved supplier quotes for this planned purchase line` (German:
`Zeige gespeicherte Lieferantenangebote für diese geplante Einkaufsposition`).
These exact phrases are case-insensitive, with an optional final `?`. Send the
human-selected plan and line as a separate optional request field:

```json
{
  "text": "Show saved supplier quotes for this planned purchase line",
  "planned_purchase_line": {
    "plan_id": "c0a60144-7b6f-4fa2-bb25-8d9043de4f50",
    "sku": "NM-1000",
    "revision": "A"
  }
}
```

The context is accepted only for this goal. Select the exact SKU and material
revision from the plan; send `"revision": null` explicitly for an unrevisioned
line. Missing plan, SKU or revision selection returns clarification
(`planned_purchase_line`). Invalid selectors return 400. An optional
`supplier_id` (canonical non-nil UUID) narrows the lookup, and `limit` is an
optional integer from 1 to 20, defaulting to 20.

Registry requires `procurement.proposal.read`, `procurement.supplier-quote-draft.read`
and `master-data.article.read` in the verified scope, with a verified actor.
It forwards only the original bearer and verified scope selectors to the
[Procurement discovery GET](../../contracts/openapi/procurement-v1.yaml),
which also checks the grants and resolves the exact line and Article.
The result uses the existing `answer` representation with `source:
"deterministic"`, the relative owner path and exact filters as `evidence`,
and the unchanged `{items, truncated}` owner result as `data`. Empty `items`
means no saved matches. `truncated: true` means more matches exist; filter
by supplier to narrow the results. HTTP 404 means the exact plan line is not
visible in scope, 401/403 indicate denied access, and 503 means the owner
is disabled, unavailable or did not return usable evidence.

The goal works regardless of `allow_model` and never invokes the provider.
Quantities, price basis and net amounts are frozen owner evidence. No
current eligibility, selection, recalculation or write takes place. No new
grants, migration, contract major or deployment defaults are required.

### Supplier quote review handoff (#368)

A buyer can submit `Review supplier quote: 2 cases of 12, EUR .45 per 100`
with `allow_model: true`. This bounded pilot accepts explicit English `Review
supplier quote:` or German `Lieferantenangebot prüfen:` entry phrases, followed
by at most one quantity clause and one price clause, comma-separated. Use
`case`/`cases` (the pilot spelling for `CASE`), `piece`/`pieces` (`EA`), or an
explicit uppercase unit code, and `of` for a reported pack size. Prices use an
explicit supported currency and decimal point. An omitted `per` leaves both
basis fields unknown; a bare `per 100` leaves the unit unknown, and `per 100
pieces` supplies it. Other or competing interpretations require clarification
(`quote_terms`). Decimal values
are strings. The reported pack size is quote evidence, never a conversion rule.

The optional `quote_selection` object carries human-selected `article_id` and
`supplier_id` (canonical non-nil UUIDs) and an explicitly entered
`quote_reference` (nonblank, up to 240 characters, no controls). Each field
is optional; the object is valid only for a quote review. The model receives
the question only, returns bounded commercial fields, and cannot choose IDs,
scope, URLs, policy or a rule. The gateway checks the proposal against the
literal terms. Registry requires the existing Procurement draft-write, Master
Data article-pack-rule-read and partner-read grants in the verified scope
before calling the model. There is no new grant.

`kind: "supplier_quote_review"` has `source: "model"`, `terms` (the shape of
[Procurement `SupplierQuoteTerms`](../../contracts/openapi/procurement-v1.yaml),
with nullable fields), `reported_pack_size` (decimal string or null),
`missing` (field names) and `preview` (owner evidence or null). `missing` can
name `article_id`, `supplier_id`, `quote_reference`, `quantity`, `price_amount`,
`currency`, `price_basis_value` and `price_basis_unit`. `quantity` is null
unless both quantity fields are available; `unit_price.per` carries nullable
`value` and `unit` independently. No owner call is made with missing terms.
Model-disabled and model failure results stay in the existing clarification
flow. The classic quote form continues to call Procurement directly.

With complete terms Registry sends only the terms to
`POST /v1/procurement/supplier-quote-draft-preview/policy-versioned`, forwarding
the verified selectors and original bearer. Procurement resolves the selected
Article's current scoped pack rule and the selected supplier, validates the
units and calculates using its current policy. Registry returns the unbound
revision 2 calculation as `preview`. No scoped match returns 404, invalid
terms 422, and a mismatch between the reported pack size and the owner's rule
returns 409. This is a read-only observation and can be evaluated again.

Transfer the terms to the [existing explicit review and save
flow](supplier-quote-policies.md#review-save-and-retry), allocating the draft
ID in the UI. The UI must request the draft-specific preview, show the current
owner calculation (including any changed rule or policy), and wait for buyer
confirmation. The owner rejects stale bound reviews and replays unchanged
authorized saves using the same draft ID, terms and token. Registry never
requests a bound token, returns a save command, or dispatches a save or purchase.
Removing `procurement` disables the quote capability. No migration or
deployment default changes.

`GET /v1/admin/workspace-model-health` requires `platform.health.read`.
It reports `embedding: "disabled"` and the fast route's configuration state (`disabled`, `unrouted`,
`misconfigured`, `configured`) and `last_observation` (`responded`, `unavailable`, `timed_out`,
`rejected`, or `null` before any completed attempt). An observation is not a
readiness guarantee or evidence that a proposal was valid. `configuration_error`
is `policy`, `missing_profile`, `unsupported_capability`, `invalid_provider`,
`invalid_secret`, `invalid_trust_anchor` or `null`. The report does not expose profile
names, endpoints, secrets, question text or usage details.

The additive `capabilities` object has `chat` (the `fast` route only) and
`embedding`. Each entry has `configured` (a route is declared, even if its
configuration fails validation), `usable` (Registry has a locally callable
adapter), and `reason` (`null` when usable). No model config yields `disabled`;
no route yields `unrouted`. Configuration failures use the categories above.
An embedding route without metadata reports `missing_embedding_settings`;
invalid dimensions, batch size, index version or a reused chat model ID report
`invalid_embedding_settings`. A missing or mismatched index declaration
reports `incompatible_index`. A valid embedding declaration reports
`adapter_unavailable` and has `usable: false`. Embedding-specific validation
does not disable chat. Existing shared policy and route-reference validation
still applies to both. `last_observation` remains the indication of runtime
chat failures, independent of local usability; the status endpoint never
probes a provider. The original top-level fields retain their existing meanings.

Disable model assistance by removing `model` and recreating Registry; remove
`ERP4US_WORKSPACE_INTENT_CONFIG` to remove both pilot routes. No data migration.
The UI continues to send only the goal, verified-session selectors and explicit
`allow_model` opt-in; it never constructs operator config or sends profile names,
secrets or URLs. Preserve the existing clarification and manual routes from
[UI #72](https://github.com/erp4us-org/erp4us-ui/issues/72) and
[UI #76](https://github.com/erp4us-org/erp4us-ui/issues/76). Profile
administration and richer telemetry remain under [#191](https://github.com/erp4us-org/erp4us/issues/191).
[Platform #88](https://github.com/erp4us-org/erp4us-platform/issues/88) owns
demonstrator wiring and qualification against refreshed immutable runtime
evidence. Mount config/CA/token only in the optional Registry role and keep the
AI-off configuration available for rollback. The fixture evidence does not
qualify a deployed gateway, provider model, or VPS network policy.
[#158](https://github.com/erp4us-org/erp4us/issues/158) owns broader demo budgets.

## Synthetic verification

See the [Registry runtime candidate](registry-runtime-candidate.md) for the
isolated container proof and exact image evidence.

On a disposable runner with the pinned Rust toolchain, Docker and OpenSSL,
build `registry`, `master-data` and `inventory` with `cargo build --locked`.
Install `tests/integration/requirements-observer.txt` in the observer test
environment and run `python tests/integration/workspace_intent.py`. It starts
the three binaries, a disposable MongoDB replica set and HTTP/TLS fixture
models bound to loopback. TLS uses a locally generated CA and nonresolving
hostname. It exercises scoped Article and stock reads, denied egress,
wrong hostname and trust anchor, redirect rejection, malformed proposals,
missing/over-limit usage, deadlines, redaction and AI-off behavior.
`cargo test --locked -p registry -p erp4us-model-adapter` covers
typed proposal rejection, capability and quota boundaries, timeout and
cancellation.
