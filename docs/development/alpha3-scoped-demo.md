# Alpha.3 scoped Demo identity

[#469](https://github.com/erp4us-org/erp4us/issues/469) defines a disposable,
opt-in identity for one visitor to review a synthetic NovaMotion Automation
workflow, try a non-binding Sales draft and inspect available service health.
The [principal](../../contracts/examples/identity/alpha3-scoped-demo-principal.json)
is an operator-side SDK identity-policy entry. It does not change owner routes,
default grants, ordinary Preview roles or the separated execution actors used
in [Platform #166](https://github.com/erp4us-org/erp4us-platform/pull/166).

## Platform binding

| Field | Local synthetic reference |
|---|---|
| Keycloak realm / username | `erp4us-alpha3-demo` / `demo` |
| Issuer | `https://127.0.0.1:9443/realms/erp4us-alpha3-demo` |
| OIDC public client / audience | `erp4us-workspace` / `erp4us-master-data` |
| Login | Authorization Code with PKCE S256; exact redirect `http://127.0.0.1:4200/auth/callback`; self-registration and direct password grants disabled |
| Verified subject / stable actor | `80125f68-0e91-4486-ac10-511857d3b533` / `80125f68-0e91-4486-ac10-511857d3b533` |
| Tenant / organization | `ddcae139-c1e8-47d2-8b48-349cb6f30ce5` / `feb9ba8d-4caa-458d-9f07-fa3aa38e2ea1` (NovaMotion Automation only) |

`python3 scripts/preview-identity.py prepare-scoped-demo DIR` creates a fresh
identity directory beneath an operator-owned private temporary directory. It
generates a local certificate and private login material. Use a disposable
Keycloak realm store with `DIR/provider` and `DIR/realm` mounted read-only using
the Preview layout. This is a separate realm on the reference Preview port;
run it separately from the ordinary Preview. After realm import and startup,
`python3 scripts/preview-identity.py configure-scoped-demo DIR` fetches the
realm JWKS over verified local HTTPS and writes `DIR/demo-oidc.json` for the
client setup. Mount only `identity-policy.json` and `issuer-jwks.json` into the
business/diagnostics owners. `GET /v1/session` is the verified actor and grant
projection; it does not confer authority on its caller.

Platform should bind the verified subject of its own disposable issuer to this
same principal and use the issuer's JWKS and configured owner audience; the
local cert and login material are throwaway and must stay local. Select the
tenant and organization with the existing headers on business routes. The
owners match them against verified grants. Platform reads use separate
platform permissions and have deployment-wide scope inside this synthetic
stack; do not install this profile with a shared or real-data diagnostics
boundary. Disable the profile by removing the subject binding and recreating
affected owners with their regular policies. Stop and discard the disposable
realm and synthetic data when the rehearsal ends. No migration is required.

## Owner grant and route matrix

The JSON above is the exact allowlist. Here `O` is `/v1/sales/orders`, `M` is
`/v1/manufacturing`, `I` is `/v1/inventory/reservations/{order_id}/{line_id}`,
and `P` is `/v1/procurement/proposals/by-plan/{plan_id}`. Existing owner
contracts still govern availability, parameters and response semantics.

| Owner | Grant | Existing operation |
|---|---|---|
| [Master Data](../../contracts/openapi/master-data-v1.yaml) | `master-data.article.read` | GET `/v1/articles`, `/{id}` under that collection, `/v1/articles:find-by-sku`, `/v1/articles:find-by-name`; POST `/v1/articles:search` (query) |
| Master Data | `master-data.article-unit-roles.read` | GET `/v1/articles/{id}/unit-roles` |
| Master Data | `master-data.classification.read` | GET `/v1/classification/attributes`, `/v1/classification/attributes/{id}`, `/v1/classification/classes`, `/v1/classification/classes/{id}/revisions/{revision}` and its `/articles` page; GET `/v1/articles/{id}/classification` and `/revisions/{revision}` under that classification |
| Master Data | `master-data.partner.read`, `master-data.unit.read` | GET `/v1/partners`, `/v1/partners/{id}`, `/v1/units/{id}`; POST `/v1/partners:search` (query) |
| Master Data | `master-data.supplier-catalog.read` | GET `/v1/supplier-catalog`; POST `/v1/supplier-catalog:preview-prices` (calculation) |
| [Sales](../../contracts/openapi/sales-v1.yaml) | `sales.order.read` | GET `O`, `O/{id}`, `O/{order_id}/lines/{line_id}/dispatch` (dispatch requires the execution proof capability) |
| Sales | `sales.order.draft.create` | POST `O`: save and replay a non-binding draft, with the usual customer and product checks |
| [Manufacturing](../../contracts/openapi/manufacturing-v1.yaml) | `manufacturing.plan.read` | GET `M/products`, `M/bom-revisions/{sku}/{revision}`; POST `M/requirements:preview` (calculation) |
| Manufacturing | `manufacturing.production-run.read` | GET `M/orders/{order_id}/lines/{line_id}/production-runs/{sku}/{revision}/release` and `/completion` when the execution proof capability is enabled |
| [Inventory](../../contracts/openapi/inventory-v1.yaml) | `inventory.reservation.read`, `inventory.material-plan.read` | GET `I`, `I/material-plan`, `I/material-plan/procurement-handoff` and `I/material-plan/{plan_id}/shortages` where enabled; the shortages query also needs `manufacturing.plan.read` |
| Inventory | `inventory.production-readiness.read`, `inventory.stock-threshold.read` | GET `I/material-plan/execution-readiness/{sku}/{revision}` and `I/material-plan/{plan_id}/current-leaf-allocation` (execution proof, also check `inventory.material-plan.read`); GET `/v1/inventory/warehouses/{warehouse_id}/stock-threshold` |
| [Procurement v1](../../contracts/openapi/procurement-v1.yaml), [v2](../../contracts/openapi/procurement-v2.yaml) | `procurement.proposal.read`, `procurement.purchase-order.read` | GET `P`, `P/terms`, `P/approval`, `P/purchase-orders`, and supported issued-order views under it, including `/{purchase_order_id}/lines/{purchase_line_id}/receipt-status` with the receipt projection enabled. For applicable v2 views refer to the v2 contract and its prerequisites. |
| Procurement | `procurement.manual-draft.read`, `procurement.supplier-quote-draft.read` | GET `/v1/procurement/manual-drafts/{draft_id}`, `/v1/procurement/supplier-quote-drafts/{draft_id}` and its supported saved variants; configured quote listing at `P/configured-quote-drafts` also checks proposal read. |
| [Diagnostics](../../contracts/openapi/diagnostics-v1.yaml) | `platform.health.read` | GET `/v1/admin/application-health`: readiness, fixed JetStream summaries and observed relay heartbeat |
| [Diagnostics runtime](../../contracts/openapi/diagnostics-runtime-preview-v1.yaml) | `platform.runtime.read` | GET `/v1/admin/runtime` with no scope headers or query; without the optional observation artifact returns `unavailable` |
| Registry Workspace (optional) | `platform.health.read` | GET `/v1/admin/workspace-model-health` if the Workspace intent router is configured; status summary only. POST `/v1/workspace/goals` delegates authorized reads to owners; Registry does not add business grants. |

Sales confirmation, Procurement approval and issuance, Inventory receipt
posting, Manufacturing release/completion and dispatch posting still require
their separate grants. Review observed receipts in Procurement; Inventory's
receipt checkpoint and its purpose-limited Procurement receipt source are
unavailable to Demo. Live logs and both service restart operations are denied.
The observer registration view requires the same management grant as its
mutations, so it is unavailable in Demo, as are observer lifecycle commands.
The Demo profile has no user/grant, Keycloak admin, secret/configuration
inspection, database/broker console, installation/update/reset, or other
operator view. Do not invent capabilities for missing read APIs. The optional
Registry status summary is not a provider inventory or a credential view.

## Evidence and candidate intake

The Backend CI uses the same JSON with an explicitly opted-in signed fixture
subject (`synthetic-alpha3-demo`). The existing NovaMotion v2 Compose proof
first executes the Automation scenario with the separated actors, then uses a
single signed Demo token to review live records, save and replay a draft, and
exercise scope and permission denials. The existing Registry exercise checks
model-off and configured synthetic model health projections and direct Registry
mutation refusals. The runtime view in
this fixture proves authorization and the unavailable response, without a
host artifact. The isolated Preview generation check covers the account and
policy binding. Real signed OIDC login and browser navigation on the selected
installed images, including direct ingress denials and observation data if
configured, belong to [Platform #167/#168](https://github.com/erp4us-org/erp4us-platform/issues/167).
The #166 source rehearsal used other identities and does not qualify this one.

The SDK identity and messaging pin is
`b726c8774d8e596ab289e45ea41fd1f0a001bdbb`, also used by the Backend source
in #166. After this slice is merged, select a successful canonical `main`
`ci.yml` push run whose source contains #469 and has an SDK pin verified
against the selected consumer revisions. Record the source SHA, run ID and
attempt, and the same-attempt seven-role `backend-runtime-linux-amd64-<sha>-<attempt>`
artifact (and separately verified Registry ZIP, if selected). Reuse the
[#301 promotion procedure](promotion-301/README.md#operator-procedure).
PR evidence cannot supply that producer; publication requires the later
immutable registry readback receipt. Standard candidate images do not
include the disposable execution proof features. See the [frozen owner
capability matrix](alpha3-owner-execution.md) for what the restricted
installation can qualify and where the workflow stops.
