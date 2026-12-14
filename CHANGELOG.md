# Changelog

## Unreleased

- Documents `0.2.0` accepts native `.eml` and a bounded Outlook `.msg` mail subset as byte-preserving downloads. Additive owner checks support Sales `0.2.0` quotations and orders, Procurement `0.2.0` supplier quotations and v1 issued purchase orders, Master Data `0.3.0` partners, and Manufacturing `0.2.0` stock-run completions. Enable the new routes through [Documents owner configuration](docs/development/documents.md#business-references-and-ui-handoff); existing Article, PDF, stored versions and scope checks require no migration. The workspace SDK resolves to merged revision `b9d199c90e54e9912615c04dd6e3227b2cea4e38`, including `erp4us-service-runtime` `0.2.0` and `erp4us-s3` `0.1.0`.
- Added a facet summary for Article classes (`GET /v1/classification/classes/{id}/revisions/{revision}/facets`) in Master Data: exact per-attribute value counts, numeric minimum and maximum, recorded and unknown totals, optionally narrowed by the same typed criteria as the class article list. Additive v1 read; existing classification, catalog and article routes are unchanged. A real-MongoDB proof defines screws, motors and timber purely through the API.
- Added the Documents service (`services/documents`, optional runtime, contract `documents-v1.yaml`): immutable checksum-verified document versions in private S3-compatible storage with MongoDB metadata, owner-authorized business references, a searchable paginated directory, categories, short-lived actor-bound downloads, audit history, and recovery of interrupted uploads. Additive; no existing service is modified.
- Added an optional read-only model assistant (`assistant_v1`) to the Registry workspace gateway. It uses authorized Master Data and Inventory reads and returns owner evidence. Metered routes share one explicitly provisioned, single-writer monthly ledger that refuses further paid calls after an unsettled charge, including after restart. Public-demo mode permits only free loopback without upstream. Deterministic search and the legacy AI-off health response are unchanged. The OpenAI-compatible adapter gained chat, JSON mode and embedding transport.
- Added a scoped, paginated Inventory stock directory (`GET /v1/inventory/stock`) with article, warehouse, location and pool filters and sorting, and atomic, replay-safe stock transfers between warehouses with linked issue and receipt journal rows. Additive v1 API with the new `inventory.warehouse-stock.directory.read` grant; existing Inventory routes, holds and other services are unchanged.

- Added revision-aware BOM management to Manufacturing: a searchable directory, draft authoring with optimistic concurrency, validation against Article lifecycle, immutable release, exact multi-level explosion with extended and aggregated quantities, and bounded where-used paths with explicit incompleteness. Additive v1.1.0 API with new `bom-revision.draft` and `bom-revision.release` grants; legacy BOM routes, planning and other services are unchanged.
- Added Article product master data to Master Data: scoped lifecycle with history, standard-part and company-preferred policy, directional approved substitutes, private S3-backed images (decoded and validated, thumbnails, primary/ordering/alt text, orphan recovery), and a combined catalog query with indexed filters. Additive v1 API; existing clients are unchanged and no other service is modified.
- Added a loopback Keycloak login, verified organization selection, and a persisted NovaMotion manufacturing catalog with a browser-based BOM and gross requirements view.
- Added idempotently seeded NovaMotion customers and suppliers plus a scoped, paginated partner directory with optional profiles.
- Added a platform-only application readiness view with real probes, and an explicit reset command for the isolated synthetic preview.
- Added scoped Sales drafts with catalog-backed customer and product snapshots and exact EUR totals. Drafts do not confirm an order or reserve inventory.
- Added explicit Sales confirmation with an atomic outbox and recovery-aware JetStream publication.
- Added replay-safe Inventory consumption and a linked reservation view with actual reserved and outstanding finished-goods quantities.
- Added persisted material netting against pinned multilevel BOMs. Planning reserves available components and shows uncovered production and purchase quantities without creating orders.
- Added authorized shortage handoff through JetStream and scoped, replay-safe Procurement proposal drafts. No approval or purchase order is created.
- Added Article Relay heartbeat visibility to platform diagnostics, separate from readiness and runtime state.
- Added versioned draft purchase terms with verified supplier snapshots and exact EUR unit prices and totals. Saving does not issue or approve orders.
- Added platform-only JetStream backlog and acknowledgement counters for the Inventory and Procurement consumers.
- Added opt-in budget approval stages for exact purchase draft and policy revisions, with separate approvers and no automatic purchase.
- Pinned Debian's `libzstd1` security update in the service images while the upstream Bookworm image still ships the earlier package.
- Replaced the shared demo bearer token with verified OAuth access tokens and per-operation grants scoped to the tenant and organization.
- Added a local German/English Angular workspace for registering and retrieving articles, with labeled icon buttons and a keyboard-driven browser scenario.

- Established the architecture baseline, public roadmap, contribution process and licensing proposal.
- Drafted a language-neutral service manifest, article semantic descriptor and business event envelope.
- Added local Master Data article registration and lookup with MongoDB, Compose and CI checks.
