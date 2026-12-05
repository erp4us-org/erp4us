# Roadmap

Development checkpoint: 2026-12-05. This is a dependency and priority order, not a release schedule. Workstreams may overlap. The existing GitHub milestone IDs, requirement IDs and historical evidence remain stable. A verified development slice is not a production release.

## GitHub milestone map

### Delivery sequence

| Order | Workstream and existing milestone | State | Exit evidence / remaining work |
|---|---|---|---|
| 1 | [Platform Foundation](https://github.com/erp4us-org/erp4us/milestone/2) and [Business Foundation](https://github.com/erp4us-org/erp4us/milestone/4) | Core development baseline established; remaining acceptance open | Scoped identity, durable NATS delivery, Article and partner/unit contracts; finish remaining metadata, replay and policy evidence. |
| 2 | [Engineering Foundation](https://github.com/erp4us-org/erp4us/milestone/7), [repository migration #190](https://github.com/erp4us-org/erp4us/issues/190) | Independent repositories and source-build integration verified; finish development handoff | Backend, UI, SDK and Platform have protected CI; immutable Cargo Git pins and source rehearsal. Finish schema ownership, legacy PR disposition and [development test images](https://github.com/erp4us-org/erp4us-platform/issues/25): security scans, publication, digest-pinned instructions and real invocation. Artifact-only product distribution is a separate release gate. |
| 3 | [Order-to-Procurement MVP](https://github.com/erp4us-org/erp4us/milestone/3) and [Manufacturing Preview](https://github.com/erp4us-org/erp4us/milestone/5) | Integrated synthetic development proof; remaining business acceptance open | Preserve verified order, reservation, purchasing, receiving, production and shipment evidence; extend current standalone Platform rehearsal beyond its explicitly reported stages, finish process history/documents and operational acceptance. |
| 4 | [Solution-First Workspace](https://github.com/erp4us-org/erp4us/milestone/6), [#191](https://github.com/erp4us-org/erp4us/issues/191), [#192](https://github.com/erp4us-org/erp4us/issues/192), [#235](https://github.com/erp4us-org/erp4us/issues/235) | Current product focus | One accessible global entry for supported authorized goals; build-blocker explanation, inventory availability, purchase draft, supplier confirmation, optional grounded model assistance and a first reviewable document/email intake slice. Classic operation must work without AI. |
| 5 | [Deployment Lifecycle & Public Demo](https://github.com/erp4us-org/erp4us/milestone/8), [tracker #140](https://github.com/erp4us-org/erp4us/issues/140) | Next major delivery target | After the development image and selected strategic slices are verified, rehearse a restricted-access single-VPS demonstrator using pinned assets, synthetic data and reproducible lifecycle; verify isolation, reset, recovery and resource measurements before any public exposure. No hosting action is authorized by this roadmap. |
| 6 | [Community Preview Readiness](https://github.com/erp4us-org/erp4us/milestone/1) | Public exposure / distribution gate, not a blanket development blocker | Qualified artifacts, access and abuse controls, restore, documented limits, security and operator approval. Public website concepts and synthetic recordings are not a live ERP release. |
| 7 | Solution Designer and continuous adaptation [#189](https://github.com/erp4us-org/erp4us/issues/189), [#191](https://github.com/erp4us-org/erp4us/issues/191), contextual regulatory risk [#239](https://github.com/erp4us-org/erp4us/issues/239) | Initial discovery proof / further vertical slices planned | Reviewable discovery and blueprint, capability mapping, configuration diff and sandbox validation; first contextual risk evidence with explicit unknowns and qualified review. Deliver bounded examples before the demonstrator where practical; full RFC completion is not a prerequisite for restricted-access rehearsal. |
| 8 | Broader business capabilities and extensibility | Ongoing backlog | Extend useful vertical workflows, independent service registration, documents and approved agent/API channels; prioritize evidence and customer outcomes rather than module count. |

## Verified development baseline

- [Backend #120](https://github.com/erp4us-org/erp4us/pull/120) is merged. Historical manufacturing evidence below remains tied to its tested revisions.
- [Platform #11](https://github.com/erp4us-org/erp4us-platform/pull/11) integrates the isolated runtime observer and scoped browser/API proof. [Platform #28](https://github.com/erp4us-org/erp4us-platform/pull/28) exercises reviewed supplier confirmation date updates on exact source pins.
- [SDK #21](https://github.com/erp4us-org/erp4us-sdk/pull/21) proves Python JetStream interoperability; [SDK #22](https://github.com/erp4us-org/erp4us-sdk/pull/22) reconciles ownership and locked consumption evidence. No crates.io publication or final schema authority transfer is claimed.
- [UI #24](https://github.com/erp4us-org/erp4us-ui/pull/24) provides the global workspace entry for Article lookup, purchase drafts and supplier confirmation. [UI #25](https://github.com/erp4us-org/erp4us-ui/issues/25) tracks material blocker explanations.
- [Backend #244](https://github.com/erp4us-org/erp4us/pull/244) provides historical pinned material-shortage evidence; [#245](https://github.com/erp4us-org/erp4us/issues/245) tracks current eligible allocation. Historical plan totals must not be presented as current stock.
- Optional model foundations are integrated in [#237](https://github.com/erp4us-org/erp4us/pull/237) and [#240](https://github.com/erp4us-org/erp4us/pull/240); [#224](https://github.com/erp4us-org/erp4us/pull/224) is a read-only discovery draft proof, not automated configuration.
- [Website #22](https://github.com/erp4us-org/erp4us-org.github.io/pull/22) adds recorded UI and explicitly labeled concepts. [Platform #26](https://github.com/erp4us-org/erp4us-platform/pull/26) adds five test-image build targets; publication is blocked by the vulnerability gate, tracked in Platform #25.

## Demonstrator acceptance sequence

1. **Development ready:** complete test-image remediation and verified adoption; reconcile repository ownership and keep exact source/contract pins.
2. **Useful business scenarios:** demonstrate supported Article lookup, reviewable purchase intent and supplier confirmation, and authorized build-blocker evidence. Add bounded inventory availability, document intake, discovery and contextual risk examples where implemented; explicitly label concepts and unsupported cases.
3. **Restricted-access rehearsal:** prepare the public Platform install inputs, reviewed operator runbook, synthetic seed and reproducible lifecycle. Measure actual host capacity; prove scoped access, no external supplier transmission, backup/restore and demo-only reset. Coordinate #144–#158 under #140. No real data, paid provider or public exposure by default.
4. **Public preview:** only after separately approved security, abuse isolation, qualified runtime artifacts, recovery and operational acceptance. Nightly reset applies only to demo data (#153); it must never affect productive data.

## Roadmap maintenance

Update the canonical roadmap and milestone trackers after material verified changes. Link exact merged PRs and CI evidence, distinguish planned / candidate / integrated development / qualified distribution, and keep central strategic requirements open while their acceptance is incomplete. Close bounded implementation issues only against evidence; split remaining release-hardening work into existing linked work packages, without deleting history or inventing completion percentages. Website copy should follow the canonical roadmap in both locales.

## Historical manufacturing integration evidence

The [Manufacturing Preview milestone](https://github.com/erp4us-org/erp4us/milestone/5) uses [tracker #119](https://github.com/erp4us-org/erp4us/issues/119) and the merged [integration PR #120](https://github.com/erp4us-org/erp4us/pull/120). The following steps retain historical branch-specific evidence; consult the current sequence above for present acceptance status.

| Step | Evidence or next gate |
|---|---|
| Sign-in, catalog and order | The draft branch runs real local Keycloak sign-in with verified tenant scope, persisted partners and pinned BOMs. An Atlas order for 10 `NM-1000` at EUR 2,490 confirms durably; Inventory reserves eligible finished stock after JetStream delivery without allocating again on replay. |
| Net material planning | The [tested checkpoint](https://github.com/erp4us-org/erp4us/commit/eaf5ee9) commits one pinned plan and actual component reservations. It recommends making ten of each subassembly and the final module and identifies five exact purchase shortages. |
| Procurement draft | The draft branch creates one Procurement-owned proposal from an authorized handoff of the five shortages. Local Compose and browser tests verify the handoff survives broker outage and replay without changing the proposal. The buyer can record scoped suppliers and exact EUR unit prices without approving or ordering anything. |
| Staged purchasing approval | An explicit [synthetic policy](docs/rfc/preview-budget-approvals.md) requires two decisions for the EUR 1,882.40 draft. Local tests prove distinct actors, stable retry and revision changes without reusing old approval. An approved draft is not a purchase order. |
| Purchase order and partial receipts | The draft branch adds [explicit local issuance](docs/rfc/preview-purchase-issuance.md) for [#23](https://github.com/erp4us-org/erp4us/issues/23): one immutable batch per plan after complete approval, with no supplier transmission. The [hosted synthetic walkthrough](https://github.com/erp4us-org/erp4us/actions/runs/46244886946/job/141289729124) verifies receiving all five lines through browser controls and recovering the first lot after loss of its reply and a real OIDC re-login. [Separate transport tests](https://github.com/erp4us-org/erp4us/actions/runs/46168424565) verify JetStream acknowledgment and replay; the scoped runtime projection is still open. |
| Production and fulfillment | The [isolated browser and ledger proof](docs/development/first-working-erp.md#run-the-isolated-production-and-dispatch-proof) records ten units at each of the three runs and ships ten. Sales shows zero outstanding delivery. The ledger confirms one dispatch, no remaining scenario stock or holds, and no duplicate or negative stock effects. The [private shipment PDF](docs/rfc/preview-document-release.md) and [linked process history](docs/rfc/novamotion-process-history.md) are still open. |
| Operational acceptance | The draft branch shows application readiness, Article Relay heartbeat age and live JetStream counters for Article, Inventory and Procurement consumers. The clean browser proof includes tenant denial and receipt recovery after re-login. Read-only [runtime inventory and redacted logs](docs/rfc/preview-runtime-diagnostics.md), editable administration and coordinated restore remain open. |

Functional evidence can be collected independently of the [Keycloak reference image advisory #121](https://github.com/erp4us-org/erp4us/issues/121) in the synthetic, loopback-only preview. A [locally rebuilt candidate](docs/development/identity.md#reference-image-qualification) passed the unchanged scan and two OIDC browser checks on amd64. The preview and CI build the approved temporary replacement without publishing an image. Real OIDC workflow checks and the image scan serve different purposes: the former proves the user journey, and the latter must pass on the selected artifact before final acceptance or distribution of the packaged preview.

See the [preview runbook](docs/development/first-working-erp.md) for the exact scope and remaining checks.



## Detailed capability and requirement priorities (retained)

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


