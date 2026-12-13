# Technology compatibility

| Area | Bootstrap choice | Next evaluation |
|---|---|---|
| Service | Rust 1.100.0, Tokio, Axum 0.8, Serde, tracing; workspace lockfile and direct dependency pins | Extract minimal SDK only after reuse is proven; add OpenTelemetry and contract-linked traces. |
| Persistence | MongoDB 8.0 and official Rust driver 3.10; authenticated local standalone for a single-document insert | Verify replica-set transactions, bootstrap/migration privileges, and backup/restore. Compare compatible alternatives only through an ADR and acceptance suite. |
| Messaging | JetStream and `async-nats` selected, not installed | Pin versions after verifying broker/client compatibility, auth, reconnect, durable pull consumers and failure tests. |
| Browser | Angular baseline as defined in the architecture, no dependencies installed | Pin an Angular/CDK-aligned release, supported Node/TypeScript, Tailwind, Lucide, and Playwright in a verified build matrix; pick ECharts only once required. |
| Identity and files | OAuth JWT verification in Master Data; [self-hosted OIDC configuration](../development/identity.md). S3 API selected, no storage distribution installed. | Verify a reference IdP deployment, online key rotation and managed organization memberships. Evaluate an S3 implementation with signed URLs and checksums; review image licenses and hardening. |
| Deployment | Compose with pinned image digests, GitHub Actions and the [erpctl development lifecycle](../development/erpctl.md) for Master Data and MongoDB | Validate signed platform releases, migration and recovery before supporting full-platform installs. Test Helm and amd64/arm64 builds before documenting additional deployment targets. |

Record each candidate's upstream support window, license, vulnerability policy, and compatibility checks before pinning. Keep deployment independent of commercial services; GitHub automates project development but is not a runtime dependency.

## Target status and federation choices

The table above records bootstrap choices. The [target diagram](baseline.md) uses the following status at each boundary; verified evidence is limited to the named scope.

| Status | Boundary | Evidence or decision still needed |
|---|---|---|
| Verified | Angular, Rust owners and MongoDB; versioned NATS/JetStream | [Local Article bootstrap](../../README.md), [delivery overlay](../../compose.delivery.yaml) and [historical Manufacturing Preview evidence](../../ROADMAP.md#historical-manufacturing-integration-evidence). Preview evidence is branch-specific. |
| Verified | Registry Workspace gateway and optional Documents/S3 development slices | [Scoped owner and model routing](../development/workspace-intent-pilot.md) and [owner-authorized Documents versions](../development/documents.md). [MCP gateway #19](https://github.com/erp4us-org/erp4us/issues/19) and broader [Documents acceptance #17](https://github.com/erp4us-org/erp4us/issues/17) remain open. |
| Selected | OIDC, logical API and Agent Gateway, Organizations, Workflow | [Master Data token verification and local IdP qualification](../development/identity.md) cover part of the target identity path. |
| Verified | Model adapter and scoped model profile routing | [Internal v1](../../crates/erp4us-model-adapter/README.md) and the [Registry Workspace pilot](../development/workspace-intent-pilot.md) cover deterministic fakes, opt-in OpenAI-compatible synthetic HTTP/HTTPS and scoped model routing. AI defaults off; production providers and paid calls are unqualified. |
| Verified | Article evidence pilot | [Registry fixture tests](../../services/registry/src/workspace/assistant/tests/retrieval.rs) exercise two in-process profiles under scoped actor and owner checks. Retrieval and model selection are independent. |
| Proposed | Broader intent and solution routing, model deployment | Production direct OpenAI-compatible, local or operator-managed LiteLLM profiles, model egress and secret administration require separate qualification. |
| Proposed | Retrieval profiles and ingestion | Compare fixed REST adapters and explicitly approved MCP read tools. External RAG is viable only where a provider enforces the approved scope before lookup and the original source can reauthorize each candidate. Self-hosted keyword search can precede vector search; Qdrant and pgvector are evaluation candidates. See the [decision and acceptance draft](../rfc/federated-knowledge.md). |

Basic ERP requires neither a model nor a retrieval datastore. An optional deployment profile must start disabled, support multiple scoped profiles, and be removable without affecting owner APIs or the deterministic path.
