# Roadmap

This is a priority order, not a release schedule. Run the smallest useful slice continuously and keep new services independently deployable.

| Priority | Deliverable | Exit evidence |
|---|---|---|
| Now | Foundation and Master Data article register/get | Compose smoke reaches MongoDB; duplicate SKU is rejected; service restart preserves the article. Draft contract checks, governance and initial threat model are present. |
| P0 | [Real identity and tenant scope](https://github.com/erp4us-org/erp4us/issues/2) | OIDC token verification with a self-hostable provider, tenant/organization membership and per-operation policies. Negative tests across tenants, organizations, wrong audience and missing permission. Retire the demo credential outside isolated tests. |
| P0 | [Reliable event slice](https://github.com/erp4us-org/erp4us/issues/4) and [versioned NATS transport](https://github.com/erp4us-org/erp4us/issues/97) | Compose replica set and JetStream with scoped credentials; exercise the shared messaging crate across Article outbox, acknowledgements, broker outage, forced restart, deduplication, quarantine/replay and trace propagation. Verify a non-destructive cutover and enforce the versioned wire contracts. |
| P1 | [Revisioned configuration reference](https://github.com/erp4us-org/erp4us/issues/98) | Prove an authorized settings snapshot and revision notification with an existing settings owner. |
| P1 | [Registry and Angular shell](https://github.com/erp4us-org/erp4us/issues/3) | Operator-approved manifests, login and scope switching, article form/detail from metadata at runtime, English/German labels and keyboard-accessible Playwright scenario. |
| P1 | Order confirmation to reservation | Master Data partners, UoM and addresses; Sales quotation, conversion, snapshots and confirmation; Inventory warehouse, ledger, availability and reservation. Test both successful and shortage variants without cross-database writes. |
| P1 | Procurement and saga history | Shortage creates a proposal; authorized approval produces a purchase order; Inventory posts the receipt, then reserves against the waiting order; show history and recoverable failures in Angular. Restart each participating service and replay duplicates. |
| P2 | Document lifecycle and external service | Tenant-scoped versioned uploads/downloads with checksums, short-lived URL and orphan cleanup; independent non-Rust example registers through the protocol. |
| P2 | Agent integration | Authorized agent discovers and uses an allowlisted MCP query and approved write using the same domain rules, with audit, dry run and no mandatory LLM. |
| Before community preview | Production and community readiness | [License and contribution terms decided](docs/community/licensing.md); validate migrations, backup/restore, sandbox and lifecycle controls; add supply-chain CI, verified builds, screenshots, demo and known limits. Obtain approval before releasing. |

Defer accounting, payroll, general-purpose workflow, WASM, marketplace and multi-region infrastructure until there is a concrete use case. Country-specific tax rules are extension work, not universal core logic. No regulatory compliance is claimed.

For business rationale, proposed M0–M7 phase gates and measurable acceptance cases, see the [requirements guide](docs/requirements/guide.md), [catalog index](docs/requirements/index.md) and [tracked backlog](docs/requirements/backlog.md). The order-to-procurement MVP remains the first cross-service outcome; a phase or capability entry is not a release promise.

## GitHub milestone map

The milestones track work across the priorities above. Integration evidence applies to the tested branch and revision. A milestone status does not establish product availability or authorize a release.

| Milestone | What it tracks |
|---|---|
| [Platform Foundation](https://github.com/erp4us-org/erp4us/milestone/2) | M0: the local Article slice and evidence for verified identity, durable messaging, contract compatibility and the first metadata-driven view. |
| [Business Foundation](https://github.com/erp4us-org/erp4us/milestone/4) | M1: business rules and bounded proofs for company scope, partner roles, identifiers and locale context. Consult the catalog for individual decisions and evidence. |
| [Order-to-Procurement MVP](https://github.com/erp4us-org/erp4us/milestone/3) | The minimum M2/M3 slices for the first recoverable order, reservation, shortage, purchase and receipt workflow ([#16](https://github.com/erp4us-org/erp4us/issues/16)). |
| [Manufacturing Preview](https://github.com/erp4us-org/erp4us/milestone/5) | A local manufacturing integration from sign-in through shipment. The exact acceptance scope is in [#119](https://github.com/erp4us-org/erp4us/issues/119); evidence in [draft #120](https://github.com/erp4us-org/erp4us/pull/120) is branch-specific. The [Keycloak image qualification](https://github.com/erp4us-org/erp4us/issues/121) remains an acceptance gate. |
| [Solution-First Workspace](https://github.com/erp4us-org/erp4us/milestone/6) | Follow-up outside Manufacturing Preview acceptance: an accessible, authorized read-only [Article lookup prototype](https://github.com/erp4us-org/erp4us/issues/85) and [evidence-backed build-blocker explanations](https://github.com/erp4us-org/erp4us/issues/126) once the necessary owner reads are integrated and verified. |
| [Engineering Foundation](https://github.com/erp4us-org/erp4us/milestone/7) | Cross-cutting engineering standards and quality gates across the application, website and community work. See the [merged foundation](https://github.com/erp4us-org/erp4us/pull/133) and the milestone for remaining checks. |
| [Community Preview Readiness](https://github.com/erp4us-org/erp4us/milestone/1) | Cross-cutting readiness: recovery, scoped documents, external service and agent integration, and community preparation. Maintainer approval is required before release. |
| [Deployment Lifecycle & Public Demo](https://github.com/erp4us-org/erp4us/milestone/8) | [Tracked delivery and verification](https://github.com/erp4us-org/erp4us/issues/140) of a reproducible installation and recovery lifecycle with `erpctl`. Public exposure depends on explicit isolation, security, recovery and operational acceptance. |
