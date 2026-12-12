# Coding in erp4us

**Mission:** Build a self-hostable, agent-native business platform and ERP that people can extend with independently built services. Read the [architecture](docs/architecture/baseline.md), [ADRs](docs/adr/0001-independent-services.md), [roadmap](ROADMAP.md) and [threat model](docs/architecture/threat-model.md) before editing.

- Use deployable bounded contexts, not a modular monolith or an application per entity. Services own invariants, databases, indexes, migrations, permissions and contracts; use only published interfaces for cross-service work. Keep shared crates limited to genuinely shared technical concerns.
- Separate domain rules, application use cases, HTTP/messages and persistence as complexity warrants. In Rust, use explicit typed errors and transformations; avoid panics in request paths. In Angular, use strict TypeScript, Signals, declarative UI and translation keys; do not evaluate manifest code. Use English for project materials.
- Keep tenant/organization and actor explicit from verified credentials. Deny by default; do not trust a client-supplied scope or granted permission. Service and agent calls have the same enforcement as human calls. Never commit secrets, log sensitive payloads or introduce unsafe production defaults.
- Use exact decimals, versioned data and historical snapshots where applicable. Persist domain writes and outbox atomically for durable events; consumers own deduplication and recovery. No exactly-once assumptions or distributed DB transaction. Make corrections to ledger entries with compensating entries.
- Define language-neutral messaging contracts before code. Use `erp4us-messaging` from the immutable [SDK Git revision](Cargo.toml) resolved in [Cargo.lock](Cargo.lock), not the retained source copy or a service-local NATS wrapper. Follow the [wire specification](docs/specifications/nats-messaging.md): protocol major first, schema major last, full versions in headers, explicit compatibility ranges and tenant authorization. Preserve existing tests and coordinate with ADRs and GitHub issues. Keep shared business models, speculative services and additional repositories out of scope without an explicit architecture decision.
- Prefer existing standards, contracts and conventions; use additive version evolution and document breaking changes/migration in an ADR or RFC. Metadata cannot grant permissions or bypass invariants. No speculative framework, unneeded infrastructure, or mandatory SaaS.
- Do not choose a license, make a release, change visibility or make consequential trust, branding or architecture decisions without approval. Follow [CONTRIBUTING.md](CONTRIBUTING.md) and the [RFC process](GOVERNANCE.md#rfc-process).

## Repository ownership

- This repository owns the Rust business services, their business contracts, and the project's architecture, requirements and roadmap.
- [erp4us-sdk](https://github.com/erp4us-org/erp4us-sdk) owns shared identity, messaging and the shared NATS envelope. [erp4us-ui](https://github.com/erp4us-org/erp4us-ui) owns the Angular workspace, design system and standalone browser tests. [erp4us-platform](https://github.com/erp4us-org/erp4us-platform) owns public deployment, cross-repository integration, distribution and `erpctl` lifecycle tooling. Start implementation work in the owning repository and coordinate adoption in a reviewed consumer PR.
- The in-tree SDK crates, `crates/erpctl/`, `ui/` and root Compose stack are [retained compatibility paths](docs/engineering/repository-compatibility.md). Keep them available for their documented consumers. Changes there require a reviewed synchronization or a documented compatibility need.

## Engineering workflow

Read the [canonical standards](docs/engineering/README.md) and [engineering and release stages](docs/engineering/release-stages.md). Before non-trivial work, use [erp4us-engineering](.agents/skills/erp4us-engineering/SKILL.md) and the [skills for the affected boundaries](docs/engineering/agent-workflow.md); if discovery is unavailable, open the linked `SKILL.md` files directly. Review comparable implementations, requirements and active PRs.

For every additional gate, environment, approval or evidence requirement, name the concrete risk for the current stage and choose the smallest effective control. Reuse matching CI and artifact-digest evidence. Keep concrete blockers separate from optional improvements and prioritize user-visible business outcomes. Preserve security boundaries, exact artifact identity, DCO, required CI and branch protection, and explicit release and public-exposure decisions. Resolve conflicting mandatory procedures through reviewed policy changes without bypassing them.

Push the first meaningful DCO-signed-off commit on the assigned branch and open a draft PR before costly local integration. Run focused local checks from the [check matrix](docs/engineering/quality-gates.md) and use existing hosted CI for expensive suites it covers. Use `format.sh` only for explicit formatting. Finish with [erp4us-code-review](.agents/skills/erp4us-code-review/SKILL.md) and the [Definition of Done](docs/engineering/agent-workflow.md#definition-of-done), including negative authorization/scope and replay evidence when applicable. Report local results, pending CI and checks neither path covered. Keep required CI and branch protection; merge readiness does not authorize publishing or exposure.

Prefer the [digest-pinned backend development image](docs/engineering/quality-gates.md#backend-development-image) for local Rust checks on Linux amd64. Use only the assigned checkout and synthetic data, run as its non-root owner, and keep credentials and Docker daemon access on the host. Use the documented native checks if the image or runtime is unavailable; record which path actually ran.

## Commit and push requirements (DCO)

- Follow the [DCO policy](CONTRIBUTING.md#sign-off-your-contributions). Use `git commit -s` for every contribution commit, including fixes and documentation. Verify the configured author identity before committing; never invent an identity or sign for another contributor.
- Before every push and PR handoff, fetch the target branch and run `python3 scripts/quality/check-dco.py origin/main HEAD` (replace `origin/main` with the actual PR base). Check all introduced non-merge commits, not just HEAD. A failed check blocks the push; report an unresolved identity or authorization problem on the issue.
- Fix missing sign-offs only for contributions you are authorized to certify. Preserve co-authors and existing trailers. Do not rewrite shared history without explicit authorization; use a lease and verify unchanged content for a sign-off-only rewrite. Merge commits that introduce no independent contribution are excluded from the automated check; any manual conflict-resolution contribution still requires appropriate certification.
- Sortie and other agent launchers must execute the same check as a pre-push gate; repository guidance alone is not enforcement. Never bypass it.

## Start with the user's decision

- Design around what someone needs to accomplish, not around CRUD screens, tables, or service boundaries. State the actor, the question or task, the desired outcome, and what would prevent it. Keep lists and tables available for comparison, bulk work and detailed evidence; do not make users reconcile several views to get the first useful answer.
- Lead with the answer, then show evidence and the next permitted step. For the [proposed build-blocker experience](https://github.com/erp4us-org/erp4us/issues/126), “Why can't I build this product?” should identify a concrete blocker such as 12 missing end plates, distinguish 20 needed from 8 actually reserved for the order, show the path through the affected assembly, and link to the authorized facts. Expected, received and allocated are different; missing or stale evidence is not proof of readiness.
- Design toward a [global workspace input](https://github.com/erp4us-org/erp4us/issues/85): one entry point to find records, ask domain questions, and start permitted workflows. Show the interpreted scope, filters or time range and ask when intent is ambiguous. Give the same useful answer through direct navigation, with a keyboard- and screen-reader-accessible path. Neither path may require AI, voice or a mandatory provider. A question or recommendation does not purchase, book, post or approve anything. Writes remain distinct, explicitly intended actions under the same owner-side rules for people and agents.
- Use diagrams and icons when they explain a relationship, quantity or decision, not just to decorate a result. A dependency path or a capacity view needs equivalent text, meaningful labels and a non-color way to identify its states.
- In the smallest workflow proof, show that the intended role can reach a correct, evidence-backed decision, recognize uncertainty or a denied step, and act without re-entering data. Check a counterexample that does not need the proposed objects, such as a service project with no warehouse. Label examples and prototypes as such; do not use them as capability claims.

In the Angular UI, pair each button's visible translated action label with a relevant icon. Hide decorative icons from assistive technology; retain native button and keyboard behavior.

## Hand off work

Before finishing or pausing a task, update the PR description with the outcome, checks run and any remaining blocker or next step. If there is no PR, use the existing task issue; for local-only work, give the handoff in the final response. Link to the diff, CI run or decision record instead of copying logs. Keep one handoff per task, not a separate diary per agent.

## Roadmap and milestone maintenance

- Before starting a task, read the [canonical roadmap](ROADMAP.md) and its linked milestone or strategic requirement. Prioritize the current delivery sequence and independently useful vertical business outcomes; do not treat every backlog item as an active assignment.
- At a material change to verified capability, dependency, milestone readiness or an actual blocker, update the affected roadmap entry and existing tracker with the merged PR, exact revision and test evidence. Keep candidate evidence distinct from integrated development, qualified distribution and deployed capability. Do not mark a whole RFC or milestone complete because a bounded slice passed.
- Reconcile the remaining acceptance criteria and linked issues; close only demonstrably completed or superseded work with evidence and preserve history. Keep release, production hardening and public exposure gates explicit. For routine changes with no roadmap impact, a normal PR handoff is sufficient.
- In independently maintained repositories, edit only the assigned repository. Record roadmap-impact evidence in the local PR/issue and link the central tracker so the roadmap maintainer can reconcile it; do not create competing roadmap copies or cross-repository writes. Synchronize public roadmap wording in both website locales through a reviewed follow-up when the canonical roadmap changes.

## Requirements engineering

Check the [catalog](docs/requirements/index.md), linked issues and open PRs before proposing a capability. Use stable IDs, a business example and a counterexample; separate a requirement, a policy option and a deployment decision. Follow the [review process](docs/requirements/guide.md), preserve earlier IDs and decision history, and link contracts, PRs, tests and evidence as work lands. Never infer approval from an issue or verification from an open PR. Validate changed records and regenerate the public index.

## Dependency changes

Follow the [monthly maintenance policy](https://github.com/erp4us-org/.github/blob/main/docs/dependency-maintenance.md). Keep alerts and grouped security updates enabled, scheduled version PRs and auto-merge disabled. Preserve lockfiles and pins; review advisories, licenses, migration and rollback, and require passing gates before manual merge. Expedite critical fixes.
