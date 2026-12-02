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
