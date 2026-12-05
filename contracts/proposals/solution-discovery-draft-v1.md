# Solution Designer discovery draft (proposal)

A purchaser or service owner and a solution designer can review the blueprint for a synthetic interview: what was confirmed, which questions are still open, and which needs can be mapped to an existing capability. The local proof covers the schema and read-only demonstration slices of [#189](https://github.com/erp4us-org/erp4us/issues/189) for [#223](https://github.com/erp4us-org/erp4us/issues/223), with the workspace and intent context of [#191](https://github.com/erp4us-org/erp4us/issues/191) and [#192](https://github.com/erp4us-org/erp4us/issues/192).

## What the two examples show

- [Purchaser](examples/solution-discovery/purchaser-v1.json): the interview confirms a threshold of `5000.00` at or above which managing-director review is requested. The currency has conflicting EUR and USD observations, and there is no evidence about whether to compare before or after tax. The amount is an exact decimal string with two fractional digits for this example; it is not a complete monetary threshold or an approval policy. Article lookup maps to the existing `master-data.article` capability. Approval remains a gap for this specific need: the staged Procurement preview in [PUR-001](../../docs/requirements/catalog/PUR.yaml) does not establish support for this customer-specific draft.
- [Service-only](examples/solution-discovery/service-only-v1.json): the owner confirms non-physical delivery only. The blueprint explicitly excludes procurement, warehouse and manufacturing, and records service sales as a gap. [PRD-001](../../docs/requirements/catalog/PRD.yaml), [SVC-001](../../docs/requirements/catalog/SVC.yaml) and [#48](https://github.com/erp4us-org/erp4us/issues/48) describe related work; the example does not verify a service sale or delivery.

## Contract and validation

- The [schema](solution-discovery-draft-v1.json) accepts exactly `1.0-draft`. `draftId` and positive `revision` identify a synthetic snapshot; no storage or revision history is implemented. This is a new proposal without a deployed reader, migration or compatibility guarantee.
- An evidence row is a typed synthetic observation with a document-local ID, a generic source role and a question/value pair. `evidenceRefs` must name all and only the rows for the question. IDs are unique; no transcript, personal identity, external locator or network fetch is involved.
- `confirmed` records an explicit choice matching all cited evidence. `unresolved` may have no evidence or agreeing evidence without a confirmation. `contradictory` is required when values disagree. Only a confirmed answer carries a value; the alternatives remain in evidence. This format does not yet model conflict adjudication or superseded observations.
- Each blueprint row points to its supporting answer via `answerRef`. `mapped` names a capability declared in the checked-in manifest, `gap` means no supported mapping is demonstrated for that need, and `excluded` means the confirmed scope does not need it. Needs and questions are local prototype terms, not new requirements or capability IDs.
- `needs-clarification` preserves open or conflicting answers. `ready-for-review` means all discovery answers are confirmed; gaps may still remain. Neither state represents sign-off, business approval or activation. The schema contains only closed records and typed values; there are no instructions, operation bindings, grants or deployment settings.

The capability lookup uses the [Master Data manifest](../manifests/master-data-v1.json) in the same checkout as the draft checker, with no live Registry. [PR #131's proposed command interface](https://github.com/erp4us-org/erp4us/blob/b87a0a0/docs/specifications/command-interface.md) binds reviewed capability metadata to typed owner queries, using [the Article descriptor](../entities/article-v1.json). This draft stops at the capability ID: it does not duplicate operation metadata, discover permissions or call an owner. [AI-001 and AI-002](../../docs/requirements/catalog/AI.yaml) record the related proposed requirements for typed actions and exact-change approval; this proof provides neither.

## Run locally

With the existing `tests/contracts/requirements.txt` installed in a Python virtual environment, run from the repository root:

```sh
python3 tests/contracts/solution_discovery/check_draft.py contracts/proposals/examples/solution-discovery/purchaser-v1.json
python3 tests/contracts/solution_discovery/check_draft.py contracts/proposals/examples/solution-discovery/service-only-v1.json
./scripts/quality/check.sh --contracts
```

The checker reads JSON, validates structure and references, derives a blueprint from confirmed answers, and compares it with the supplied blueprint and review state. It prints the derived result on success and exits nonzero on invalid input. It cannot verify the truth or provenance of supplied observations. Interviews, AI, authorized runtime discovery, a pinned Registry comparison, configuration diffs and sandbox application remain outside this proof.
