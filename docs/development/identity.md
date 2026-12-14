# Master Data identity configuration

Master Data is an OAuth resource server. It verifies RS256 access tokens against one operator-selected OIDC issuer and resource audience. It does not issue tokens, authenticate passwords or trust scopes from client input. Its local integration fixture uses a throwaway signing key to exercise the same verification path; it is not an IdP.

## Provider and directory choices

The integration boundary is OIDC/OAuth, not Keycloak. The optional loopback preview uses Keycloak as the reference provider so the browser tests exercise real sign-in. An installation can use another compatible provider after verifying its tokens, subject bindings, scopes and key rotation. Entra ID is one candidate, not a verified integration: the issued access-token format and audience must meet the verifier's contract. An LDAP directory can instead sit behind an OIDC provider that supports LDAP federation; erp4us does not bind to LDAP or infer business permissions from directory membership.

The [preview image scan](../../.github/workflows/preview-identity-image.yml) covers the locally built reference image, not the OIDC protocol. It is independent of the backend domain and database proofs. Application CI also scans the image ID used by its real OIDC tests.

## Use a self-hosted OIDC provider

1. In a provider such as Keycloak, provision a dedicated realm under HTTPS and set up an OAuth client for the application (Authorization Code with PKCE for browser clients; client credentials for a separate, least-privilege service account). In Keycloak, use an **Audience** protocol mapper on the calling client's scope: set the custom audience to `erp4us-master-data`, enable it for access tokens, and leave it off for ID tokens. Do not reuse the interactive client ID as the API audience.
2. Read the realm's `/.well-known/openid-configuration` over trusted HTTPS. Copy its exact `issuer` into the policy below, and export the public JWKS from its `jwks_uri` to `issuer-jwks.json`. Configure an RSA signing key and RS256 access tokens. The service accepts the standard `at+jwt` header type and Keycloak's `JWT` header plus signed `typ: Bearer` claim. Never supply the issuer's private key to the service.
3. Configure subject bindings using the actual `sub` of each approved principal in that realm. Do not use email addresses or user-editable attributes as identity. Assign a stable internal actor ID and only the tenant/organization permissions needed. Point `ERP4US_IDENTITY_POLICY` and `ERP4US_ISSUER_JWKS` at the two read-only files in the service container.

Example `identity-policy.json`:

```json
{
  "issuer": "https://id.example.invalid/realms/business",
  "audience": "erp4us-master-data",
  "principals": {
    "replace-with-issuer-subject": {
      "actor_id": "242a290f-4bbc-438e-aefe-e3697a8bcd16",
      "grants": [{
        "tenant_id": "ddcae139-c1e8-47d2-8b48-349cb6f30ce5",
        "organization_id": "3e793fb5-75a7-45f6-8f66-45a58fcec674",
        "permissions": ["master-data.article.read", "master-data.article.register"]
      }]
    }
  }
}
```

Grant `master-data.article.rename` separately to editors. `POST /v1/articles/{id}/rename` accepts `name` and `expectedRevision` from the last read. A successful response contains the updated Article and incremented revision; on `409`, reload the Article before deciding whether to retry. Foreign and absent Article IDs are indistinguishable to an editor authorized in the requested scope. The command does not change the SKU or publish a registration event.

Article product master data uses separate grants: `master-data.article-lifecycle.write` (lifecycle changes), `master-data.article-policy.write` (standard-part and preferred policy), `master-data.article-substitution.read` / `.write` (replacement relationships) and `master-data.article-image.read` / `.write` (image metadata and content). Reading management data, history and `POST /v1/articles:catalog` needs `master-data.article.read`; the catalog `classification` filter additionally needs `master-data.classification.read`. Preferences, lifecycle and images are per tenant and organization, so a grant in one company never exposes another company's data.

## Optional session display name

For [#458](https://github.com/erp4us-org/erp4us/issues/458), an operator can point
`MASTER_DATA_SESSION_DISPLAY_NAMES` at a read-only JSON file available to Master
Data. It maps internal actor UUIDs from that installation's identity policy to
approved human-readable names, for example:

```json
{
  "242a290f-4bbc-438e-aefe-e3697a8bcd16": "Robin Example"
}
```

The service verifies the access token and resolves its issuer subject through
the identity policy before looking up that actor's name. Review the names and
bindings together when changing issuers or reassigning subjects. Keep names
only for human actors whose names should be shown; don't put email addresses,
credentials or sensitive attributes in this file. Names are trimmed, limited
to 120 Unicode characters, and cannot be blank, UUIDs, or contain control
characters or bidirectional overrides/isolates. Invalid configured files fail
startup without logging their contents. An unset setting or an actor without
an entry leaves `display_name` absent.

Only the bearer for that actor receives the name in `GET /v1/session`
(`Cache-Control: no-store`). It is presentation data and has no effect on
permissions. Clients should render it as plain text, clear it on sign-out or
account change, and use the current verified session response. Without a name,
show generic signed-in status; do not substitute a subject, UUID, claim or
role. No extra authentication or database lookup is needed. To update or
remove names, recreate Master Data with the revised file or without the
setting. No schema migration is required.

## Optional session company and tenant labels

Set `MASTER_DATA_SESSION_SCOPE_NAMES` to the container path of a read-only JSON
file. The [synthetic NovaMotion v2 mapping](../../contracts/examples/identity/novamotion-session-scope-names.json)
contains all six exact tenant and organization pairs: Automation, Timber,
Trading, Services, Components USA and Manufacturing China. To try it locally
with the [disposable six-company identity profile](novamotion-company-catalog.md),
add this to a local Compose overlay alongside `compose.yaml`:

```yaml
services:
  master-data:
    environment:
      MASTER_DATA_SESSION_SCOPE_NAMES: /etc/erp4us/session-scope-names.json
    volumes:
      - ./contracts/examples/identity/novamotion-session-scope-names.json:/etc/erp4us/session-scope-names.json:ro
```

Recreate Master Data with the overlay and sign in with an existing synthetic
principal that has a v2 company grant. For example, an Automation reader sees
`NovaMotion / NovaMotion Automation`; a Services reader sees the Services
label. A mapping entry alone grants no membership or business access. The
labels also work without `MASTER_DATA_SESSION_DISPLAY_NAMES`; the optional
account `display_name` continues to use its existing operator file.

The scope-label file is a JSON array, at most 1 MiB, of objects with UUID
`tenant_id` and `organization_id` fields and at least one of `tenant_name` and
`organization_name`. Each label must be a string and follows the same
trim, 120-Unicode-character limit and character rules as the account name.
Null labels, unknown or duplicate fields, and duplicate pairs (including
UUID spelling variations) are invalid. An unreadable or malformed configured
file prevents startup with a generic error; the file path, IDs and labels are
never included in that diagnostic. Restrict the file to trusted operators
and approved display labels.

[`GET /v1/session`](../../contracts/openapi/master-data-v1.yaml) adds these
optional fields to each verified grant with an exact matching pair. Headers,
query selectors and token attributes do not select or supply labels. Unmapped
grants, missing labels and an unset or empty mapping omit the new fields; the
grant IDs, order, permissions and existing authorization checks are unchanged.
See the [named response fixture](../../contracts/examples/identity/verified-session-v1.json).
Consumers should treat labels as transient plain text and use neutral scope
labels when names are missing. Replace session state on credential changes
and clear names on sign-out or failed verification. The response is `no-store`.

To roll back, remove `MASTER_DATA_SESSION_SCOPE_NAMES` and its file mount
and recreate Master Data. To rename a scope, replace the file and recreate
Master Data; clients receive the current labels on their next verified session
read. Neither action changes stored data or identity grants.

## Private Workspace identity administration

The [directory OpenAPI and examples](../../contracts/openapi/master-data-identity-directory-v1.yaml)
serve an administrator who needs to find a person in a company and see
their ERP permissions and whether their account is enabled. Grant `master-data.identity-directory.read`
explicitly in each company they administer. Ordinary business, platform and demo
grants do not imply this permission. Keep the routes on private administration
ingress and keep the permission out of public demo policies.

- `GET /v1/admin/identity/organizations` lists companies in the selected tenant
  for which the caller has the directory grant. It uses the approved session
  labels and omits unavailable labels. A business grant alone does not list a
  company here.
- `GET /v1/admin/identity/users` lists the ERP memberships for the **exact**
  selected company. The verified policy supplies ERP actor IDs and scoped
  permissions. It has no named ERP role model; Workspace can display localized
  labels for the actual permissions. Multiple bindings to one actor in the
  selected company show the union of assigned permissions, with unknown
  account status; callers still have only the grants of their own verified binding.
- Both require the bearer and the usual `X-Erp4us-Tenant` and
  `X-Erp4us-Organization` selectors. Send `q` for a lowercase substring match
  (the server lowercases both operands), `limit` (1–50, default 20), and the last
  `next_after` as `after` until it is null. A user search can return an empty page
  with a continuation because it checks at most 50 scoped memberships per
  request. Reset the cursor and clear old results on scope, search or account
  change. Treat labels as plain text; use a neutral fallback for an omitted
  name. `429` means busy and `503` means unavailable; neither means no matches.

The user directory is opt-in. Provision a confidential service-account client
in the **same** Keycloak realm as the configured ERP issuer. Restrict its
Keycloak permissions to reading user profiles (fine-grained view permission if
available; `realm-management:view-users` is realm-wide and suitable for the
disposable fixture). It needs no role management, realm administration,
impersonation, user management or session mutation rights. Keep its credentials
server-side. With the Keycloak 26.8.2 reference provider, assign the built-in
`kc-admin-api` client scope as a **default** scope to this service client, so
its access token contains the realm's Admin REST API audience and scope. Keep
Keycloak's Admin API audience validation enabled. Configure Master Data with:

| Setting | Value |
|---|---|
| `MASTER_DATA_KEYCLOAK_DIRECTORY_CLIENT_ID` | The dedicated confidential client ID |
| `MASTER_DATA_KEYCLOAK_DIRECTORY_SECRET_FILE` | Path to a read-only secret file readable by the Master Data process |
| `SSL_CERT_FILE` (when needed) | Trusted PEM roots for the HTTPS issuer, mounted read-only |

The Master Data process must reach the HTTPS issuer under its configured
hostname; the owner client derives the token and Admin API routes from that
issuer and follows no redirects. Both client settings must be present together.
Master Data indexes the same immutable operator policy used by the verifier at
startup (up to 16 MiB when this adapter is enabled); replace the mounted policy
and recreate dependent owners together.
There is no directory database or separate identity file. The adapter only
fetches Keycloak accounts for canonical local UUID subjects already bound in the
requested ERP scope. Status is `enabled`, `disabled`, `not_found` (exact owner
lookup returned `404`), or `unknown` (e.g. ambiguous binding or nonlocal subject).
An enabled account does not prove active sign-in. A disabled or missing account
can still have an ERP policy membership. An approved display name takes
precedence over Keycloak given/family name. Email, username, issuer subject,
credentials and grants in other companies are excluded.

Rollback: remove both Keycloak adapter settings and the secret mount, then
recreate Master Data; authorized callers get `404` for the user listing. Remove
the directory grant to withdraw both directory capabilities. There is no data
migration. Existing `GET /v1/session` clients see the same response shape.

For a disposable owner proof, [`identity_directory.py`](../../tests/integration/identity_directory.py)
generates a realm import and synthetic ERP policy with `prepare <fresh-directory>`.
Use an isolated network with HTTPS `keycloak:8443`, a trusted test CA as `ca.crt`,
and `master-data:8080`. Import the generated realm JSON in Keycloak, provision
Master Data with the generated policy, directory secret and public `jwks`
output, then run `verify` from the same network. After stopping Keycloak, run
`outage` against the still-running owner to assert the explicit unavailable
response. These fixtures are disposable; never import the test realm into a
shared provider.

### Session timing and remaining owner requirements

[`GET /v1/session/timing`](../../contracts/openapi/master-data-v1.yaml) returns the
current verified bearer's `exp` as epoch seconds. Even a fresh access token
does not establish the SSO or refresh session lifetime. The reference
[Keycloak session representation](https://github.com/keycloak/keycloak/blob/26.8.2/core/src/main/java/org/keycloak/representations/idm/UserSessionRepresentation.java)
exposes `start`, `lastAccess` and clients, but no authoritative expiry instant.
[Keycloak's validator](https://github.com/keycloak/keycloak/blob/26.8.2/services/src/main/java/org/keycloak/services/managers/AuthenticationManager.java)
uses live user and authenticated client session state, including remember-me,
idle activity and realm/client settings. The public Admin representation lacks
the inputs for those exact decisions. The four SSO/client idle/max observations
therefore return `unknown`. A zero, inherited setting or missing evidence must
not be shown as unlimited, and the token timestamp must not drive a session
countdown. Platform owns rollout and session policy: agree on the selected
realm/client policy and an authoritative observation (including an explicit
owner meaning for unlimited) before offering such a countdown.

The existing ownership boundaries leave these follow-ups under [#389](https://github.com/erp4us-org/erp4us/issues/389):

| Action | Required owner capability |
|---|---|
| Create/invite | Provisioning and an ERP membership command with explicit delegation, idempotency, and reconciliation if either owner fails. A Keycloak user alone has no ERP membership. |
| Change roles/membership | A writable authoritative ERP grant interface with atomic revision comparison, exact tenant/company delegation, a reviewed set of delegable permissions, and audit/replay evidence. The deployed grants are read-only process snapshots. |
| Deactivate or revoke sessions | A reviewed mapping from the ERP scope to the accounts and sessions it may affect. Keycloak account disable and its Admin user/session logout act across a realm or SSO session, including other clients. Owners using offline JWT verification also need an invalidation policy for already issued access tokens. Existing self sign-out remains available. |
| Read-only impersonation | An explicitly delegated, expiring credential that all affected owners can recognize and constrain to reads, exact scope and a no-higher-privilege target. It needs audited reason, original and effective identities, and explicit revocable exit. Keycloak's unrestricted target session cannot establish those guarantees. |

## Scoped business operations

Supplier catalogue stewards need `master-data.supplier-catalog.import` to submit up to 20 bindings to `POST /v1/supplier-catalog:import`. Each entry supplies `supplierId`, exact `value`, and `articleId`; both records must be in the authorized scope and the partner must have the supplier role. Identical retries return `204`, including after an uncertain response. Contradictions return `409` without applying any new bindings. A temporary persistence failure may return `503`; retry the same batch, not a modified one. Lookups use `GET /v1/supplier-catalog?supplierId=<uuid>&value=<encoded-value>` with `master-data.supplier-catalog.read`. An absent binding and a binding in another scope both return `404`. The catalogue is included in whole-database Master Data backups; do not drop it when rolling back the app.

### Preview a synthetic supplier price list

A buyer with `master-data.supplier-catalog.read` in the selected tenant and organization can use [`POST /v1/supplier-catalog:preview-prices`](../../contracts/openapi/master-data-v1.yaml) with the verified scope headers and a JSON body containing `supplierId` and `csv`. This is a read-only query with a body, using the existing catalogue lookup grant. The API accepts one explicitly selected supplier and one bounded, unquoted CSV format:

```csv
supplier_item_id,price,currency,unit,effective_date
M-48,12.50,EUR,EA,2027-03-17
```

The [typed result](../../contracts/schemas/supplier-price-preview-v1.json) retains each original line and its line number. An exact `M-48` binding for supplier S1 yields the scoped Article ID and Master Data mapping source. A binding for supplier S2 cannot resolve S1's input, even if the printed code is identical. A missing binding is indistinguishable from one outside the selected scope. An unavailable lookup is explicit and the response discards all mapping results for that request. Invalid or conflicting rows remain visible. Treat echoed source as untrusted text when rendering it; there is no spreadsheet or formula processing.

Master Data's binding is immutable and has no revision. Procurement holds transaction-specific draft and issued purchase terms; there is no owner contract for current, effective-dated supplier catalogue prices. The match therefore reports `currentPriceUnknown`, with no authoritative price, price revision or provenance to return. Even if a purchase line records EUR 10.00/EA, it cannot establish a change from EUR 10.00 to EUR 12.50. It also cannot establish no change, a stale current price, or a currency or unit mismatch. No database or grant migration is needed; rolling back removes only this additive query.

#### Follow-up: price change command and approval

A future owner contract needs authorized effective-dated terms, explicit freshness, revision and provenance, and exact comparison of like currency and units. A separate command and approval policy would need to bind the reviewed source rows and expected revisions, recheck scope and current terms at apply time, and reject stale or conflicting evidence. The preview has no write or approval path.

Send `Authorization: Bearer <access-token>` with the `X-Erp4us-Tenant` and `X-Erp4us-Organization` UUIDs on business requests. Each header selects scope, never grants it. Invalid access tokens return `401`; missing or invalid scope returns `400`; a subject without the exact scope and operation grant receives `403`. For a caller allowed to read the selected scope, IDs outside that scope are indistinguishable from missing IDs (`404`).

Units and partners require their own `master-data.unit.read`, `master-data.unit.register`, `master-data.partner.read`, and `master-data.partner.register` grants. Article grants do not imply access to these resources. The optional Compose Article relay selects only its broker-authorized demo tenant; it leaves other tenants' outbox entries pending. HTTP identity does not grant broker access.

Partner stewards need `master-data.partner.addresses.write` to replace billing and delivery addresses together, and `master-data.partner.roles.assign` to add a customer or supplier role to an existing partner. Each command checks the expected revision and returns `204` on success; reading the updated partner separately requires `master-data.partner.read`. After a conflict or an uncertain response, read the current partner before retrying. Role assignment never removes a role. A partner ID missing from the authorized tenant and organization returns `404`.

Sales and Procurement can read the partner's current roles and addresses through the [Master Data v1 API](../../contracts/openapi/master-data-v1.yaml) with `master-data.partner.read`. Keep the agreed details on confirmed documents independently of later Master Data changes. The address and actor fields are optional v1 additions. Existing profiles keep their original shape and supply the same addresses to both v1 representations without a backfill. During a rollback, an older binary can read the original profile fields; it does not expose standalone addresses or the new commands. Reinstalling the newer binary exposes persisted standalone addresses again.

## Synthetic supplier quote proof

For a fresh disposable loopback Preview, `ERP4US_PREVIEW_SUPPLIER_QUOTE_PROOF=1`
at `python3 scripts/preview-identity.py prepare` enables the NovaMotion quote
proof. The existing `production` buyer gains quote draft read/write and
pack-rule read (partner read is already granted). The synthetic
`catalog-steward` gets pack-rule read/write and unit registration to prepare
`EA` and `CASE`, with no Procurement grants. These grants apply only to the
NovaMotion tenant and organization in this opt-in realm. The existing
`compose-oidc` CI job signs in through Keycloak and uses the resulting access
tokens at both owners. Use a fresh realm both to enable and to remove the
proof; provisioning rejects changes to an existing realm's account roster.

With the same bearer and scope selectors, use the
[Procurement v1 API](../../contracts/openapi/procurement-v1.yaml) to:

1. POST exact terms to `/v1/procurement/supplier-quote-draft-preview` and
   review the returned terms, supplier, pack rule/revision and exact and
   rounded amounts. Preview requires the quote write and both owner-read
   grants because it checks the same inputs as save. It does not create a draft.
2. After explicit confirmation, POST the reviewed terms and `rule_id` and
   `rule_revision` to `/v1/procurement/supplier-quote-drafts/{draft_id}`.
   Keep the same ID and body for retries. A stale rule on a new save requires
   another preview. Save creates a non-binding draft.
3. GET the same draft path with the draft read grant to recover the
   historical calculation, including its original pack rule.

## Rollout and limits

This replaces the demo token before the first release. Existing MongoDB documents need no migration; to retain local demo article access, bind a subject to the same tenant and organization IDs. Stop the previous container before recreating it with the new config. Use short token lifetimes. To rotate keys, make the new public key available alongside the current one and recreate the service before switching signing keys; remove retired keys after outstanding access tokens expire. A membership change takes effect when the service is recreated with the updated policy. There is no automatic JWKS refresh or Organizations service yet. Do not expose the development Compose stack externally; a real deployment needs trusted TLS ingress and operational review.

## Reference image qualification

For [#121](https://github.com/erp4us-org/erp4us/issues/121), an unpublished amd64 candidate was built from the official Keycloak 26.8.2 commit `e514445f9dcdabc5bdcf67cab56c1e49655de067`. The only dependency override was Guava `33.8.0-jre`; the built distribution contained the checksum-verified Maven Central artifact, not a JAR replaced in the official image. The server build used checksum-verified Temurin 21 and Maven 3.9.16; packaging used the upstream UBI layout and digest-pinned UBI bases.

The retested local OCI image ID is `sha256:1a54f8c56f89bc7c41a6e143f34e35be8eadcd1a88e91066f5d0b36f421c75a7`. The unchanged Trivy 0.76.2 gate reported no fixable high or critical finding. The Guava finding was absent; five high findings without a vendor fix remained visible. The CycloneDX SBOM SHA-256 is `678dd07f5207b10828aa6b7e01505d8ea1367321fe4c117f819741237dc9f391`.

The exact scanned image imported a clean realm in a disposable loopback project and passed two real OIDC Playwright cases: authorized NovaMotion planning and rejection of a different tenant's access. This is amd64 evidence for that image, not full receipt-flow or arm64 qualification. The test project was stopped and the original preview containers and volumes were preserved. The local image ID is not a published registry digest.

The [published candidate](public-artifact-inventory.md) has a separate provenance record. The [publisher](../../.github/workflows/publish-preview-identity.yml) uses [`infrastructure/preview-identity/Dockerfile`](../../infrastructure/preview-identity/Dockerfile) with a verified Java builder. The [pin check](../../scripts/quality/identity-image-pin.py) compares the complete committed publisher input tree against the [pin](../../infrastructure/preview-identity-image.json). The published candidate remains tied to source `014ce2eae7cfba52aae415027e45597f6591be14`; a later backend revision with identical publisher inputs can select that digest. The real OIDC job still verifies its attestation, pulls the exact amd64 digest, and scans the image ID used in Playwright.

The optional loopback preview (`scripts/demo-start.sh` via [`compose.preview-identity.yaml`](../../compose.preview-identity.yaml)), the independent advisory workflow and the backend CI changed-source fallback build from the checkout's [`infrastructure/preview-identity-dev/Dockerfile`](../../infrastructure/preview-identity-dev/Dockerfile). This recipe sits outside the publisher input tree and shares its build context for the Guava patch. It retains [#270](https://github.com/erp4us-org/erp4us/pull/270)'s bounded Maven Central retries and canonical Apache archive fallback on transport failure. Either download must match the same SHA-512 before extraction. Keep the recipes aligned outside Maven transport. A separately built image has the source provenance of the checkout and recipe used to build it; the shared local tag does not confer the published digest's attestation. The advisory workflow builds and scans the development recipe, and backend CI scans whichever image it actually runs.

For changes to the publisher inputs, reuse requires a freshly scanned and attested amd64 digest from the approved main-only publisher and a separately reviewed pin update. An official fixed digest still needs the same advisory and real OIDC checks. Keep the preview loopback-only; this is not a production artifact or support commitment for other platforms.
