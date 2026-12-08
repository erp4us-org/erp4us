# Engineering and release stages

[Maintainer decision, 2026-12-08 (#350)](https://github.com/erp4us-org/erp4us/issues/350). Deliver useful business functionality first. Use the simplest supported setup for the intended audience and qualify the exact thing that will run.

| Stage | Intended use | Evidence and controls |
| --- | --- | --- |
| Development | Feature development and isolated synthetic testing. | Run focused local build, lint, type, unit and changed-function checks as applicable. Push a DCO-signed-off draft PR before costly local integration; use existing hosted CI for expensive suites it covers. Disclose what ran, what is pending and what remains unverified. Merge through normal review and required CI. |
| Alpha | Synthetic-data demonstrator targeting `demo.erp4us.cloud` with `auth.erp4us.cloud`. | Passing required CI for the selected revisions; exact runtime image digests/platforms and verified install on simple Compose; business smoke through real HTTPS/OIDC, including tenant/organization and role denials. Keep admin interfaces and internal stores private; enforce public traffic and mutation limits, and use separate strong admin secrets. Document applicable vulnerability assessment for the exact artifacts and intended exposure, and prove how the operator stops and recovers the demo (restart with retained state or reseed disposable synthetic data as appropriate). |
| Beta | Broader, explicitly approved trial of supported workflows and environments. | Carry forward applicable Alpha controls. Broaden integration across supported workflows, installations and upgrades; verify coordinated backup and restore, failed update handling and recovery across stores. Document supported limits and the conditions for participation and use of data. |
| Production | Supported release and operation with real business data. | Full security, release and operational qualification: supported architectures and upgrade/migration paths, applicable security and supply-chain gates, signed immutable release artifacts with provenance, monitoring and incident response, and tested backup, restore and recovery against declared objectives. Obtain explicit release and operational approval. |

## What a decision authorizes

Merge readiness is a decision about a reviewed change and its required checks. Publishing an artifact, releasing a bundle and exposing an environment each require their own applicable evidence and maintainer authorization. Passing a PR, a source rehearsal or an authenticated pull does not qualify different published bytes, a clean install or public ingress. An isolated or private rehearsal does not clear a public exposure blocker.

Record evidence once in the existing PR, CI run or operator runbook and link it from the decision. Include the revision/digests, tested scope, outstanding gaps and the applicable approval. Reuse matching evidence when inputs, trust scope and freshness still match. Preserve immutable release tags, digests and evidence, valid contributor attribution, required CI, branch protection and applicable security controls. Unresolved security blockers stop the affected publication or exposure. This policy does not approve any deployment or publication.

The official publication and recovery work remains under [#144](https://github.com/erp4us-org/erp4us/issues/144) and [#149](https://github.com/erp4us-org/erp4us/issues/149).
