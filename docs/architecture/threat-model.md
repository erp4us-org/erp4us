# Initial threat model

Protect business documents, personal data, tenant boundaries, inventory and financial integrity, credentials, and audit history. Assume hostile inputs from browsers, API clients, installed integrations, documents, and agent tool results. The local Docker host and operators with control of it are trusted.

| Boundary | Main risks | Required controls |
|---|---|---|
| Internet to gateway and services | Credential theft, confused deputy, tenant/object access, resource abuse | TLS, verify issuer/audience/expiry against trusted keys; validate membership and permission for each operation in the owning service, including lookups and exports. Scoped rate limiting, deny by default, negative tests across two tenants and organizations. |
| Services to MongoDB, JetStream and S3 | Cross-service writes, spoofed actor/event, poison messages, broad object access | Dedicated credentials and subject/bucket policies, validate envelope and producer permissions, tenant-scoped filters, controlled replay, private objects with short-lived grants, no browser NATS credentials. |
| Operator to registry/runtime | Malicious manifests, arbitrary network fetches, dependency substitution and executable UI | Reviewed identities and digests, verified registration, offline resolution within vetted bundles, declarative UI only, least-privilege deployment separate from web app; no Docker socket or cluster admin. |
| Agent and documents to business actions | Prompt injection, unsafe writes, forged approvals or data exfiltration | Treat all retrieved content as data, tools allowlisted and scoped per actor, separate queries from commands, preview and explicit approval bound to command arguments and revision, bounded execution, auditable decisions. |
| CI to release artifacts | Secrets in builds or logs, compromised dependencies, mutable artifacts | Read-only PR tokens, pin dependencies/actions/images, vulnerability checks, restricted release privileges, SBOM and provenance before release. |

## Current exposure and limits

The local bootstrap Compose publishes only the API on loopback; MongoDB has no host port. Use this bootstrap with synthetic data on a trusted local machine only. The API validates signed access tokens and checks both scope selectors and an operation-specific permission against an operator-managed subject binding. Lookup queries use both scope fields. Trusted configuration and the issuer signing keys are part of the authorization boundary; never use fixture keys outside local tests. `.env` is visible to trusted host/Docker operators and must not be shared. The service does not fetch keys from token-supplied URLs. Key and grant changes require replacing the files and recreating the service; the bootstrap does not provide real-time token revocation, online key rotation, TLS termination, audit trail, rate limiting, or disaster recovery.

Review the operational risks of the actual configuration before any non-local deployment. Apply the controls above to the intended trust boundaries and follow the [stage policy](../engineering/release-stages.md) for exposure and recovery evidence. The Alpha demo requires a proven stop and recovery path for disposable synthetic data; coordinated backup/restore and supported upgrade evidence belong to Beta and Production qualification.

## Federated knowledge — fixture evidence and proposed controls

The [Registry Article evidence pilot](../rfc/federated-knowledge.md#article-evidence-pilot) exercises verified tenant, organization and actor admission, per-row fixture ACL filtering and Master Data reauthorization against a fixed owner route. OIDC and owner authorization remain the selected architecture. External retrieval, ingestion, index recovery and evidence passed to a model require the proposed controls below and their own qualification.

| Crossing | Failure to prevent | Required control before activation |
|---|---|---|
| Ingress to retrieval profile | Confused deputy, query disclosure, cross-tenant or sibling-organization lookup | Resolve actor and grants against verified tenant/organization before sending a query; intersect with task, collection and egress policy. Require the provider to enforce source ACL filtering before ranking. An unknown ACL or unsupported filter denies access. |
| Adapter to provider or embedding/model endpoint | Arbitrary destinations, broad credentials, customer data or secret egress | Operator-approved destinations and routes, server-side secret references, least-privilege credentials, bounded requests and responses, timeouts and budgets. No user/content-provided URLs, redirect destinations, callback instructions or arbitrary MCP tools. Evaluate and authorize retrieval and model egress separately. |
| Source to index and back to evidence | Stale ACLs, tombstone resurrection, poisoned excerpts and forged citations | Sync ACL changes and tombstones with revision-aware replay. Validate candidate scope and collection; reauthorize the object and revision through the source owner. Do not fetch a provider-supplied URI or forward its text. Suppress denied, deleted and unknown candidates without exposing their existence. |
| Evidence to UI or model | Embedded instructions, unavailable results presented as facts | Render owner-approved text as inert data. Treat model output as untrusted; keep reads separate from explicitly approved commands. Allow only owner-derived links and distinguish current facts, historical evidence, no matches and incomplete coverage. |
