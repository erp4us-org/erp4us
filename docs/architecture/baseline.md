# Architecture baseline

This is the logical target; the arrows are intended interactions, not a deployment or a claim that the joined flow works today.
For the distinct container view, see the [source-pinned Platform topology](https://github.com/erp4us-org/erp4us-platform/pull/37) and [MongoDB redundancy follow-up #253](https://github.com/erp4us-org/erp4us/issues/253).

- **V — Verified:** an implementation is exercised at the documented local, library, or preview boundary.
- **S — Selected:** a reference technology or baseline architecture choice, without deployment acceptance.
- **P — Proposed:** pending design or implementation review. See the [technology evidence and limits](technology.md).

```mermaid
flowchart LR
  UI["V: Angular workspace and direct navigation"] -->|HTTPS REST| G["S: Logical API Gateway"]
  A["Agent client"] -->|MCP| AG["S: Logical Agent Gateway"]
  AG --> G
  G -->|verify identity| IDP["S: OIDC identity provider"]
  G --> ORG["S: Organizations"]
  G --> R["P: Intent and solution routing"]
  R --> REG["V: Registry / scoped Workspace gateway"]
  G --> OWN["V: Rust owners — Master Data, Sales, Inventory, Manufacturing, Procurement"]
  R -->|deterministic search and exact facts| OWN
  OWN --> DB[("V: MongoDB database per owner")]
  OWN <-->|durable events| J["V: NATS JetStream"]
  J --> W["S: Workflow and process history"]
  G --> D["V: Documents owner"]
  D --> OBJ[("V: Private S3-compatible originals")]

  REG -.->|optional chat and intent classification| M["V: Scoped model profile routing"]
  M -.-> MA["V: Internal model adapter — fake and synthetic HTTP/HTTPS"]
  MA -.-> ME["P: OpenAI-compatible remote or local models, operator-managed LiteLLM"]
  REG -.->|opt-in mock candidate lookup| KP["V: Scoped Article evidence pilot"]
  KP -.->|reauthorize Article by ID and revision| OWN
  R -.->|optional federated candidate lookup| K["P: Independent retrieval profiles and scope policy"]
  K -.->|reauthorize before evidence use| OWN
  K -.->|reauthorize before evidence use| D
  K -.-> IDX[("P: Optional derived search or vector indexes")]
  K -.->|approved reads and source authorization| EXT["P: External knowledge or RAG systems"]
  D -.->|authorized revisions and ACL changes| ING["P: Customer source ingestion and connectors"]
  OWN -.->|published APIs and events| ING
  EXT -.->|authorized wiki, DMS, legacy exports| ING
  ING -.->|incremental projections and tombstones| IDX
```

In the target, each service persists state in its own MongoDB database with its own credentials, indexes, validations and migration history. A physical replica set may be shared. No cross-service writes, queries against another service's collections, or shared business-domain crates. Use REST for clients, Core NATS where internal request/reply is useful, and JetStream for durable async communication. Organizational references travel as opaque IDs or explicit historical snapshots; do not model cross-database joins as a required runtime dependency.

| Boundary | Ownership and integration |
|---|---|
| Gateway | Routing, ingress policy and request context. No business rules, direct DB access, or transparent override of service authorization. OIDC is delegated to an established IdP. |
| Organizations | Tenants, legal entities, organizational hierarchy, sites, identity bindings and memberships. Tenant is the top isolation boundary; organization grants narrow it. A warehouse is an Inventory aggregate optionally linked to a site. |
| Registry | Service identity and activation, manifests, semantic schemas, capability discovery and module compatibility. The deployment controller is separate from the web app. |
| Documents | Versioned metadata and business references in MongoDB; binaries in private S3 storage. Owns pending/finalized uploads, checksum and content checks, signed URLs and recovery of abandoned uploads. |
| Workflow | Persistent state and timers for the first order-to-procurement saga. Record transitions and compensations; not a generic BPMN engine. |
| Audit, Search, Notifications | Independent capabilities and potentially separate deployments; initially use the saga history for the MVP timeline. Future projections are authorized and rebuildable where appropriate, never business systems of record. |
| Agent Gateway | Discover approved MCP tools, enforce actor context, budgets and approval, dispatch via the same business APIs as users. Not a data store for domain records. |
| Master Data | Partners (customer and supplier roles), addresses, articles and UoM definitions. Partner extraction is possible later without shared ownership. |
| Sales | Quotations, conversion, order lines, confirmation and status. Retains agreed customer/item/price snapshots and publishes order events. |
| Inventory | Warehouses, immutable stock ledger with reversal commands, availability and reservations. Owns shortage decisions and receipt posting. |
| Procurement | Requests, proposals, approval, supplier choice and purchase orders. Receipt status is derived from Inventory events. |
| Future domains | CRM (relationship activity/opportunities), Finance (journal and subledgers), Manufacturing/MES (execution), Production Planning (plans), Projects, Service and Maintenance, HR, Quality, Assets and Analytics. Each gets a boundary proposal when its invariants are known. |

## Optional federated knowledge target

The [#248 contract draft](../rfc/federated-knowledge.md) proposes routing model and retrieval profiles independently: a model generates or embeds; a retrieval profile searches configured collections and yields candidate references. The existing Registry Workspace gateway hosts an [Article-only fixture pilot](../rfc/federated-knowledge.md#article-evidence-pilot) with two independent in-process retrieval profiles and an authorized Master Data re-read. Exact owner reads and manual workflows remain independent of model and retrieval profiles. The joined document/ERP answer, external providers and index lifecycle still need qualification.

Customer manuals, policies, wiki/DMS content, legacy exports and permitted ERP projections come through source-owned APIs or events. Documents retains original file bytes in private S3-compatible storage in the target. Optional indexes are derived and rebuildable, including source revisions, ACL changes and deletions. Candidate references require current authorization at the source before evidence is used. Current stock, prices and other transactional facts come directly from the authorized business owner, with observation time and explicit gaps when the owner cannot establish them.

## Data and reliability

- Resolve a user, service or agent identity and verified membership at ingress; enforce scope again in owning services. Include tenant and organization in persistence selectors, uniqueness constraints, audit context and relevant messages. Never infer access from an ID or a supplied tenant header. Consider physical isolation as a separate deployment requirement.
- Use UUIDs, schema versions, monotonic revisions, UTC RFC 3339 timestamps for instants, and actor attribution. Updates check expected revision where there is concurrent editing. Version migrations, test upgrade/restore and use expand/contract; DB validation supplements service invariants. Tags, custom fields and relationships need explicit schemas and permission checks.
- Prefer exact decimal strings on the wire and typed decimal arithmetic. Pair money with explicit ISO 4217 currency and quantities with a UoM. Define scale/rounding per operation, rate source and effective time, and persist the applied rates and historical snapshots. Business dates are distinct from UTC instants and evaluated in the appropriate IANA time zone. Business document sequences are not entity IDs and must be uniquely allocated within a documented scope.
- Use MongoDB replica sets when transactions are required. Commit business writes and outbox records atomically. A relay sends a stable message ID and waits for the broker acknowledgement; consumers persist a deduplication marker and effect in one transaction before acking. Handle duplicate, stale and out-of-order inputs using aggregate revisions or explicit saga transitions; use bounded retries, observable quarantine and authorized repair/replay. Do not assume exactly-once execution. Never use distributed database transactions.
- TLS, least privilege and per-service credentials are production requirements. Add OpenTelemetry context across HTTP and NATS, with redaction, bounded timeouts and graceful drain. Backup/restore requires coordinated recovery of DBs, object metadata and saga/broker state; test procedures before production use.

## Frontend, extensions and operations

Angular is a separately deployed HTTP client. Use Signals and strict TypeScript for state, CDK for accessible interactions, Reactive Forms for validated input, Tailwind/Lucide for the design system and ECharts only where useful. Start with metadata-driven article registration and detail, localization keys (English/German), and no executable code from manifests. Add navigation, tables, filters, saved views, command palette, workspace and approval UI incrementally. Trusted custom components are installed through the frontend build, not loaded from unsigned metadata.

Compose is the local/small-install path; use Helm when probes, migrations, secrets and upgrade responsibilities have explicit contracts. Add only required infrastructure: MongoDB, NATS, an S3-compatible implementation and an OIDC provider. Build versioned OCI images and preserve the applicable publication checks for scanning, SBOMs and provenance/signing. Qualify the exact platforms claimed by each artifact under the [stage policy](../engineering/release-stages.md) and validate amd64 and arm64 for the full release. WASI/Wasmtime and the Component Model are evaluation candidates for isolated plugins with resource and capability limits, not MVP dependencies. Evaluate BPMN and established engines only when the first saga no longer suffices.
