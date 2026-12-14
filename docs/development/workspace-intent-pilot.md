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
do not satisfy text routes. The intent classifier invokes only `fast`. `assistant` and
`reasoning` serve only `assistant_v1` (below) and never provide fallback for
`fast`; without an `assistant` section they never connect or load a secret. An embedding profile may declare its own provider model
ID and input limits for validation. No embedding profile is callable.

An unrouted `fast` leaves deterministic routing available. A missing profile,
incompatible capability or invalid active adapter disables model calls and
sets the platform health category. A malformed config document or invalid owner
sockets are startup errors. The model configuration and mounts are read at startup;
recreate Registry after changing them.

### Trusted HTTPS opt-in (#314)

To use an operator-managed OpenAI-compatible HTTPS gateway such as LiteLLM,
in a private rehearsal, replace the `model` object with the following shape
and [provision its ledger](#budget-and-fail-closed-behavior). The prices are
synthetic and the reserved address/name are unusable without a fixture.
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
      },
      "cost": {"metered": {"input_micro_eur_per_million": 1000, "output_micro_eur_per_million": 2000}}
    },
    "assistant-text": {"capability": "text"},
    "reasoning-text": {"capability": "text"},
    "retrieval-vectors": {"capability": "embedding"}
  },
  "budget": {
    "monthly_limit_micro_eur": 5000000,
    "ledger_file": "/var/lib/erp4us/model-ledger.json"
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
  The fast route sends the JSON-quoted question and the classification
  template. It does not forward the user bearer, verified scope, warehouse
  selector or owner data. If separately opted in, `assistant_v1` can also
  send bounded authorized owner data as tool results. Use synthetic inputs
  for this rehearsal.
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
failover, or probes that generate. Every paid call is metered in the shared ledger
(see Budget and fail-closed behavior); without a `budget` section only the
legacy loopback `fast` route runs, as a free route.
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
characters and eight normalized terms. Unrecognized mode values
return 400; omit the mode to use goal routing.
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

The [synthetic Article evidence pilot](../rfc/federated-knowledge.md#article-evidence-pilot)
uses a separate opt-in mode on the same route. It returns the classical result
alongside bounded fixture references reauthorized by Master Data.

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

### Natural Article lookup (#610)

For the conversational input ([UI #282](https://github.com/erp4us-org/erp4us-ui/issues/282)),
send `{"text":"Motoren suchen"}` to `POST /v1/workspace/goals` with the same
bearer and selected tenant and organization. The same deterministic routing
applies in `assistant_v1`. Examples:

| Input | Read |
|---|---|
| `motor`, `find motor`, `Motoren suchen?` | Ranked Article search for `motor` |
| `find servo motro`, `Suche großer Motor` | Ranked Article search for the multiword terms; Master Data verifies any typo matches |
| `nm-motor` | Ranked Article search, exact `NM-MOTOR` SKU first even if another Article's name is `nm-motor` |
| `NM-1000`, `Find article with SKU NM-MOTOR` | Exact owner SKU lookup; a missing SKU does not trigger a fuzzy search |
| `Find article named Servo motor` | Exact owner name lookup |

A bare single term is an Article lookup after existing goal rules are applied.
Use a supported read form (for example `find`, `search for`, `finde`, `suche`, or
final `suchen`) for multiword terms, or use `article_search_v1` for text already
known to be literal. The natural route maps the standalone terms `motoren` and
`motors` to `motor`; this is neither general translation nor compound-word
splitting. Existing stock, partner and quote routing still applies. Write
requests do not fall back to ranked search. The ranked read does not accept a
warehouse selector or quote/line context.

The ranked response uses the v1 `answer`/`no_match` envelope above with
`source: "deterministic"` and `evidence: "/v1/articles:search"`. Keep the
selected scope when opening any returned Article ID. Empty with
`truncated: true` remains an incomplete `answer`; only a complete empty search
is `no_match`. Invalid owner search terms return 422, insufficient scope/grants
return 403, and unavailable owner evidence returns 503. Recognized Article
reads bypass provider calls and model budgets regardless of `allow_model` or
provider health. Other goals that require optional model help retain their
existing disabled, unavailable, timeout and budget clarifications.

Company labels come from the verified `GET /v1/session` grants
([#584 scope labels](identity.md#optional-session-company-and-tenant-labels)):
use `tenant_name` and `organization_name` when available, joined by the exact
IDs. Labels never select scope or grant access. The v1 NovaMotion catalog
contains `NM-MOTOR` (`Servo motor`) only in its seeded company; the separate
v2 companies have their own catalogs. For example, the
[named v2 fixture](../../contracts/examples/identity/novamotion-session-scope-names.json)
distinguishes `NovaMotion Components USA`, where a seeded coupling matches
`motor`, from `NovaMotion Services`, where a complete empty result is expected.
No owner upgrade beyond the existing `exact_sku_first` contract, data
migration or new permission is needed; rolling back Registry removes the new
routing, and literal catalog search remains available.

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

Compatibility: without an `assistant` section the response is exactly the
legacy shape above (it is asserted byte for byte by
`tests/integration/workspace_intent.py` and a Registry unit test), so existing
Workspace clients and AI-disabled deployments are unaffected. Only an operator
who adds an `assistant` section opts in to the additional `assistant` object and
`capabilities.assistant` entry. `configuration_error` may additionally be
`invalid_limits`, `invalid_budget`, `missing_ledger`, `ledger_locked`,
`ledger_unsettled`, `public_demo_paid_disabled`, `unknown_cost` or `invalid_price` when the
shared budget rules reject a route; the fast route then reports `misconfigured`
and sends no request.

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

## Model-assisted read-only assistant (`assistant_v1`, #516)

Operational issue [#516](https://github.com/erp4us-org/erp4us/issues/516) adds
an optional bounded assistant to the same `POST /v1/workspace/goals` route. It
serves [#235](https://github.com/erp4us-org/erp4us/issues/235) (provider-neutral
connectivity), [#158](https://github.com/erp4us-org/erp4us/issues/158) (budgets),
[#85](https://github.com/erp4us-org/erp4us/issues/85) and
[#192](https://github.com/erp4us-org/erp4us/issues/192). It adds no service,
database or competing gateway. A model never authorizes anything, never reads
MongoDB and never calls an owner itself: it only proposes one typed tool call
at a time, and the gateway validates it and runs it with the caller's own
bearer and verified tenant/organization.

### What a user can do

Send `{"text":"Which parts have motor in their description?","mode":"assistant_v1","allow_model":true}`.
The model picks an approved read-only tool, the owner returns authorized data,
and the model explains it. The response always carries the owner evidence, so
the answer can be checked.

Tools (offered only when the caller holds the grants of the matching catalog
entry; the model cannot name any other tool):

| Tool | Owner read | Notes |
| --- | --- | --- |
| `article_search {query}` | Master Data `POST /v1/articles:search` | ranked SKU/name matches |
| `article_by_sku {sku}` | Master Data exact SKU lookup | |
| `article_get {article_id}` | Master Data `GET /v1/articles/{id}` | id must come from an earlier result |
| `partner_search {role, query}` | Master Data `POST /v1/partners:search` | `customer` or `supplier` |
| `partner_get {partner_id}` | Master Data `GET /v1/partners/{id}` | id must come from an earlier result |
| `stock_below {threshold}` | Inventory stock threshold | only with a user-selected `warehouse_id` |
| `material_shortages {}` | Inventory material-plan shortages | only with a user-selected `shortage_context` |

Additional goal fields (rejected with 400 outside `assistant_v1`): `session_id`
(a canonical UUID for per-session token limits), `effort` (`standard` or
`deep`; `deep` needs the optional `reasoning` route), and `shortage_context`
(`order_id`, `line_id`, `plan_id`, all canonical UUIDs the user selected). The
question is at most 600 bytes. `quote_selection` and `planned_purchase_line`
are not accepted in this mode. Shortages are historical net-plan evidence, not
a build-readiness decision.

### Deterministic first

The existing parser runs first. Exact filters, a bare SKU such as
`NM2-AUT-00002`, customer/supplier phrases and the documented threshold forms
never reach a model. Requested writes or overrides (`reorder`, `delete`,
`ignore ...`) are refused without a model. Only open questions the parser
cannot map go to the assistant. With no `model`, no `assistant` section,
`allow_model: false`, an unapproved scope, a failing provider, an invalid reply
or an exhausted budget, the response is a `clarification`
(`model_disabled`, `model_unavailable`, `model_timed_out`, `model_invalid`,
`model_budget`, or `assistant_limit`) and every deterministic function keeps
working. Three outcomes are never conflated:

- no matching business records: a step with `outcome: "no_match"` or `no_evidence`;
- insufficient authorization: HTTP 403 (from the gateway grants or the owner);
- provider failure: a `model_*` clarification.

### Result

`kind: "assistant_answer"` with `source: "model"`, `answer` (text or `null`),
`grounding`, `steps` and `usage`. Each step has `step`, `tool`, validated
`arguments`, owner `evidence` path, `outcome` (`found`, `no_match`,
`no_evidence`, `rejected`), compacted `data` and `data_truncated`. `usage`
reports `model_calls`, `tool_calls`, known `input_tokens`/`output_tokens`,
`unreported_calls` and `charged_micro_eur`.

`grounding` is `verified` when every digit-bearing token in the
answer can be matched against the cited owner results. The question and
model-chosen arguments do not count as evidence. Otherwise it is
`withheld`, `answer` is `null` and only the owner evidence is returned. This is a
heuristic guard against invented figures, not a proof of faithfulness; the
evidence steps remain authoritative. Authoritative business calculations stay
in the owning services.

### Loop bounds and validation

At most `max_model_calls` (default 4, ceiling 8) and `max_tool_calls` (default
3, ceiling 6) per request within `deadline_ms` (default 20000). The model must
return one JSON object per turn (`call_tool`, `final` with `evidence` step
numbers, or `unsupported`); a `final` needs at least one tool result. Tool
arguments have exact keys, bounded text (1–120 characters, no control
characters), SKUs validated as in the deterministic path and IDs that
appeared in earlier owner results. Anything else is `model_invalid`; there is
no self-correction retry. The question and every tool result are passed to the
model as a JSON data document that the system prompt declares untrusted.
Tenant, organization, actor and bearer never enter a prompt. Owner data is
shrunk (lists, depth, string and total size) and stripped of `tenant_id`,
`organization_id`, `created_by`, `updated_by` and `actor_id` before it is sent or returned.

### Configuration

Add an `assistant` section and an `assistant` (and optionally `reasoning`)
route to `model`. Profiles are OpenAI-compatible: LiteLLM, IONOS models through
LiteLLM, local servers or any other compatible endpoint, with their own model
identifier, endpoint, server-side secret file, input limit and price.

```json
"model": {
  "scope": {"tenant": "...", "organization": "..."},
  "egress": "loopback_no_upstream",
  "calls_per_minute": 12,
  "routes": {"assistant": "local-assistant", "reasoning": "local-reasoning"},
  "profiles": {
    "local-assistant": {
      "capability": "text",
      "openai": {"endpoint": "127.0.0.1:18888", "model": "assistant-small", "max_input_tokens": 8192},
      "json_mode": true,
      "cost": "free"
    },
    "local-reasoning": {
      "capability": "text",
      "openai": {"endpoint": "127.0.0.1:18889", "model": "reasoning-large", "max_input_tokens": 16384},
      "json_mode": true,
      "cost": "free"
    }
  },
  "assistant": {
    "limits": {
      "max_model_calls": 4, "max_tool_calls": 3, "deadline_ms": 20000,
      "max_request_tokens": 65536, "session_token_limit": 262144,
      "max_concurrent": 4, "model_calls_per_minute": 30,
      "max_input_bytes": 24576, "max_output_tokens": 512
    }
  },
  "budget": {
    "monthly_limit_micro_eur": 20000000,
    "public_demo": true
  }
}
```

`budget` is a top-level `model` key shared by every route; it moved out of
`assistant` so that no route can bypass it. `assistant.budget` is no longer read
(`deny_unknown_fields`): an old file disables the assistant instead of running
without a cap.

Every limit has a hard ceiling; an out-of-range value disables the assistant
and reports `invalid_limits` rather than lifting a bound. `cost` is required
for each routed profile (`unknown_cost` otherwise): `"free"` is an operator
assertion for local models, `metered` prices are micro-EUR per million tokens
and must both be positive (`invalid_price` for a zero price; only an embedding
profile may have a zero output price). The one exception is the legacy `fast`
route: on loopback with no `budget` section and no `cost` it keeps working as
free, exactly as before. Any upstream (`trusted_https`) route needs a priced
`cost` and a `budget` (`invalid_budget`/`unknown_cost`) even for `fast`.
Embedding transport (`ModelRequest::Embed`, dimension and usage validation) is
implemented and tested in the adapter, but the gateway exposes no semantic
search yet because no owner publishes an authorized embedding or retrieval
interface (see the contract needs below). The `embedding` route therefore
still reports `adapter_unavailable`.

### Budget and fail-closed behavior

Every metered model profile (`fast` intent routing, `assistant`, `reasoning`
and any future embedding call) is wrapped by one provider-level meter that uses
the single shared ledger. The route is irrelevant: Generate, Chat, Propose and
Embed requests are admitted by the same code. The gateway does not retry
provider calls. A `fast` route is therefore also stopped when the assistant exhausts
the cap, and an invalid `assistant` section never opens an unbudgeted `fast`
route. A route that cannot be metered (no provisioned ledger, unknown or zero price) is
disabled at start and reports its configuration error in health.

Before every metered call the gateway atomically records a pending settlement
and reserves the worst case (maximum input and output tokens at the route's
price) in the monthly ledger.
The ledger is a small file on persistent storage; every reservation is
persisted (temporary file, `fsync`, atomic rename, `fsync` of the directory)
before the provider is contacted. If any of those steps fails, the reservation
is denied (`model_budget`) and that process admits no further paid calls.

The ledger is provisioned explicitly, once, never by a normal start:

```bash
ERP4US_WORKSPACE_INTENT_CONFIG=/etc/erp4us/workspace-intent.json registry provision-model-ledger
```

The command creates the file with zero spend at `model.budget.ledger_file`
(absolute path, existing directory) and refuses to overwrite an existing file.
A normal start never creates it: a missing file (deleted ledger, empty or
unmounted volume) disables every metered route with `missing_ledger`, so the
cap cannot be reset by losing the file. An unreadable, malformed, oversized,
unwritable or relative-path ledger disables them with `invalid_budget`.
Deterministic search and business functions keep working in every case.
Exactly one Registry may own a ledger: it holds an exclusive lock on
`<ledger_file>.lock` for its lifetime, and a second Registry on the same ledger
gets `ledger_locked` (advisory file locking; network filesystems and
multi-host sharing are unsupported). A completed call with known, in-bound
usage refunds the unused reservation. A failed, cancelled, timed-out or
unreported call keeps the full reservation. The settlement write records the
charge and clears its pending entry together. If the provider reports usage
beyond its declared bounds, Registry rejects the response, keeps the greater
of the reservation and reported charge, and leaves the ledger unsettled.

An unconfirmed write stops paid admission in the running process. If the
previous file survives an interrupted settlement, its pending count stops paid
routes on restart (`ledger_unsettled`), even in a later month. If the completed
write survives, the recorded charge is already settled. To recover an unsettled
ledger, keep metered routes disabled and preserve the file; have the operator
reconcile against provider billing and confirm that the endpoint enforces the
configured bounds before resuming. Never delete or reprovision the ledger to
clear this state. Before bringing forward spend from the earlier pilot, verify
its totals against provider records: ledgers from that pilot have no pending
field. The UTC accounting month only advances after outstanding calls are
settled; a clock rollback never resets spend. Admission serializes concurrent
reservations against `monthly_limit_micro_eur`.

A metered profile needs an absolute `ledger_file`; a metered prompt is bounded by bytes
(`max_input_tokens` minus a template allowance) because input tokens cannot be
verified before the call. Use `public_demo: true` for the public demo. The EUR 20
calendar-month ceiling (`20000000`) is validated, but the local ledger cannot
guarantee the provider's final bill. By default that mode rejects every metered
or upstream route (`public_demo_paid_disabled`) and permits only explicitly
free, no-upstream loopback profiles.

An operator who has explicitly approved billable traffic can add
`"allow_metered_public_demo": true` inside `budget`. Keep `public_demo` true
and provision the persistent ledger before startup. The opt-in permits only
metered `trusted_https` upstream profiles; the same €20 maximum and all route,
scope, token and concurrency limits still apply. The private HTTPS gateway
must enforce the configured worst-case token bounds, including hidden
reasoning, without retries or fallback. Review the prices including taxes
and fees, reconcile the bill, and keep the ledger outside disposable demo
state so a daily reset does not restore spending capacity. The operator-only
editable profiles remain restricted to their existing loopback mock policy.

Per-request tokens (default 16384), per-session tokens (default 65536,
keyed by actor and `session_id`; requests without one share a nil session; at
most 4096 sessions, idle for one hour resets), model calls per minute (default
30) and concurrent requests (default 2) apply in addition. The operator status
warns at 80% of the monthly cap; admission still enforces the full hard limit.
The ledger belongs to one Registry replica on persistent storage.

The cap is a hard local admission limit, not proof of the provider's bill. It
relies on single-replica operation, the UTC calendar month and trusted provider
cost and token bounds: the profile's prices and `max_input_tokens` must match
what is billed. A metered proxy profile requires bounds for everything billed
on the request, including hidden tokens. Disable upstream retries and model
fallback for these profiles unless the declared bounds cover their aggregate
cost. No live billed call
is made or qualified here.
Secrets are loaded from files, marked sensitive and never appear in logs,
errors, health or responses. Provider error bodies are discarded.

### Operator model status and connection test

The [Registry v1 administration contract](../../contracts/openapi/registry-workspace-models-v1.yaml)
defines `GET /v1/admin/workspace-models` and
`POST /v1/admin/workspace-models/{role}/connection-test`. Assign
`registry.workspace-model.admin` explicitly in the trusted identity policy
only to the operator, in the same tenant and organization as the model
configuration. Send the normal bearer token and both scope headers. A health
reader, observer operator or demo actor does not inherit this grant. Keep these
routes on the operator interface.

The status lists the four effective route selections, their declared
capabilities, whether each lane is locally wired, and its endpoint policy.
Embedding is configuration-only. The response identifies file-backed secret
references by kind without returning their locations or values. A usable
profile does not confirm connectivity, provider billing bounds or admission
for an individual call.

Registry still loads the trusted `ERP4US_WORKSPACE_INTENT_CONFIG` file at
startup. The API does not write that file, activate pending file changes,
change a cap or reset a ledger. To change host configuration, prepare the replacement in
the same directory, preserve its access restrictions, atomically rename it
over the file, and restart Registry after stopping the old writer. A
`restart_required` status means the file bytes differ from the loaded
snapshot; it does not validate the candidate. Validate the effective status
after restart. Syntactically invalid workspace files fail startup; invalid
model routes report unusable. Changing a referenced secret or trust anchor
also requires a restart even if the workspace file is unchanged. For config
rollback, restore the previous file and restart against the same ledger;
restoring an older ledger to roll back settings could discard spend.

Only a usable text selection with `loopback_mock: true` on its profile,
`cost: "free"`, `egress: "loopback_no_upstream"` and no `secret_file` can be
tested. Mark only isolated synthetic mock endpoints that never forward
upstream. Send an empty POST body. The test sends fixed synthetic text, has a
two-second provider deadline, and returns only a normalized observation.
Registry allows one in-flight test and one start per five seconds; the test
does not reserve budget or call an owner. Embedding and upstream profiles are
ineligible.

Amounts are exact EUR decimal strings with six fractional digits. `spent`
includes conservative worst-case charges for settled calls with unreported
usage. `reserved` contains only current outstanding reservations; `available`
subtracts both from the cap and is floored at zero. The 80% warning applies
to their sum. The read uses the same in-process writer snapshot as admission
and does not advance the ledger file to a new month. It reports `unknown`
without balances when accounting is unavailable, including an unsettled
restart or a month boundary with older calls still pending. If the UTC clock
moves backward, the last recorded period is retained. The existing ledger
format and one-time provisioning procedure are unchanged.

### Editable assistant routing

An operator can turn the assistant on or off and choose its standard and deep
profiles without restarting Registry. This is an opt-in for one tenant and
organization, using Registry's existing MongoDB replica set and model admission.
Legacy startup routing remains available for installations that do not opt in.

1. In the trusted workspace file, set `model.editable_assistant: true`, include
   `model.assistant` (an empty object uses the existing limits), set
   `model.egress` to `loopback_no_upstream`, provide a valid `model.budget`,
   and omit `model.routes` or set it to `{}`. Invalid combinations prevent
   startup; review the file before replacing it. Use one Registry instance for
   this mode. Stop the previous instance before switching configurations.
2. Pre-provision clearly named text profiles in `model.profiles`. Use profile
   IDs of 1–64 ASCII letters, digits, dots, underscores or hyphens, beginning
   with a letter or digit. Selectable profiles must be explicitly marked
   `loopback_mock: true` and point at a literal, credential-free loopback
   OpenAI-compatible mock that never forwards upstream. Set `cost: "free"` for
   unmetered mocks. To rehearse metering with synthetic prices, provision and
   retain the existing ledger and use positive prices. In `public_demo` mode,
   metered loopback profiles are ineligible and the existing EUR 20 ceiling still applies.
3. Give authorized readers `registry.workspace-model.admin` and authorized
   editors both that grant and `registry.workspace-model.policy.write` in the
   model scope. Keep the routes on the operator interface. With the verified
   bearer token and scope headers, read `GET /v1/admin/workspace-models/policy`.
   The inventory is redacted and states which profiles are eligible for each
   editable role. With no saved policy, the assistant starts disabled.
4. Send `PUT /v1/admin/workspace-models/policy` with the returned `revision` as
   `expected_revision`, an explicit `enabled` value, and the complete `routes`
   object. When enabling, `assistant` is required; `reasoning` is optional and
   serves only explicit deep requests. A missing deep route has no fallback.
   The assistant still requires per-request `allow_model` and authorized owner
   access. See the [request and readback example](../../contracts/examples/registry/workspace-model-policy-v1.json)
   and the [v1.1 contract](../../contracts/openapi/registry-workspace-models-v1.yaml).

Use the response's `active` routes as readback of current routing. `saved` can
contain disabled choices or choices awaiting review; `active` does not prove a
healthy provider or available budget. Existing model admin status and the
free-mock probe follow the active selection. On `409` or an unconfirmed
`503`, GET the policy before deciding whether to submit another edit. On
`422`, choose a compatible profile or disable with empty routes. The change is
one revision-checked, majority-journaled record in Registry's
`workspace_model_policy_v1` collection. Registry reads it from the primary
before a model-assisted request. A failed read yields `model_unavailable`;
classical Workspace paths do not depend on the policy store. An in-flight
request can finish on the selection it started with.

To roll back, submit the previous compatible choices using the latest revision,
or disable with `enabled: false` (keep compatible choices or send `{}` for
`routes`). The ledger, in-flight reservations, process rate/concurrency bounds
and session counters are shared across live edits. Retain the Registry DB and
ledger on restart; back up both for recovery. Never restore an older ledger as a
way to roll back settings. Registry reuses the saved policy after restart with
the same file bytes. A different startup file leaves an existing saved policy
inactive with `review_required`; inspect the inventory and submit a fresh edit.
Restoring the exact previous file also restores eligibility for a saved policy
bound to those bytes, so disable first if the assistant should stay off.

The editable mode covers `assistant` and `reasoning` only. `fast` and
`embedding` stay unrouted in this mode. Provider setup, network destinations,
credentials and rotation, capabilities, prices, limits, and budget provisioning
remain host configuration that takes effect on restart. The policy cannot
activate external or paid providers, discover endpoints, lift the public cap or
reset accounting.

### Run locally

```bash
cargo test -p registry --locked workspace   # shared budget, health compatibility, assistant end to end
cargo test -p erp4us-model-adapter --locked
```

`tests/integration/workspace_intent.py` (CI) additionally runs the Registry
against real owners and synthetic HTTP/TLS models. It exercises an assistant
question through the scoped Master Data search, the legacy AI-off health
response, denied upstream admission (missing budget, public demo, unsettled
ledger), and operator status and probe with scope denials, a staged file
change and persisted budget readback across a Registry process restart. It also
switches the live editable assistant between synthetic loopback profiles,
checks concurrent reservations, a rejected durable write, optimistic revision
conflict, restart readback and deterministic operation while disabled.

For a manual run, start Registry with `ERP4US_WORKSPACE_INTENT_CONFIG` pointing
at a file like the example above, with `master_data`/`inventory` pointing at the
local Master Data and Inventory services and the profile endpoint pointing at a
local OpenAI-compatible server (for example LiteLLM in front of a local model,
bound to loopback with no upstream). No paid call is made by the tests.

### Contract needs (not implemented here)

- Semantic retrieval needs an owner-published, authorized interface that
  returns candidate Article IDs for an embedding vector (or an embedding index
  with a versioned model and dimension), still filtered by verified tenant and
  organization and re-read through the owner. The Article catalog work in
  [#513](https://github.com/erp4us-org/erp4us/issues/513) is not touched here.
- Customer and supplier detail beyond Master Data partner reads, and a stock
  read for a single Article, would extend the tool table when owners publish
  them.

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
