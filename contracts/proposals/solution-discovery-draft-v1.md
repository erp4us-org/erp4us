# Solution discovery draft (proposal)

A draft format for the result of a requirements interview: which answers are confirmed, which are
open or contradictory, and which needs map to an existing capability. Schema:
[solution-discovery-draft-v1.json](solution-discovery-draft-v1.json) (`schemaVersion` exactly
`1.0-draft`). Not stored or read by any service yet; no compatibility guarantee.

Examples: [purchaser](examples/solution-discovery/purchaser-v1.json) (approval threshold with a
currency conflict) and [service-only](examples/solution-discovery/service-only-v1.json)
(procurement, warehouse and manufacturing excluded).

## Rules

- Evidence rows are synthetic observations with a document-local ID, a source role and a
  question/value pair. `evidenceRefs` names exactly the rows for a question.
- `confirmed` – an explicit choice matching all cited evidence (only confirmed answers carry a
  value); `unresolved` – no or agreeing evidence without confirmation; `contradictory` – values
  disagree.
- Each blueprint row references its answer (`answerRef`) and is `mapped` (to a capability in
  [manifests/master-data-v1.json](../manifests/master-data-v1.json)), `gap` or `excluded`.
- `needs-clarification` while answers are open or conflicting; `ready-for-review` when all are
  confirmed (gaps may remain). Neither means approval.

## Check

```sh
python3 tests/contracts/solution_discovery/check_draft.py contracts/proposals/examples/solution-discovery/purchaser-v1.json
python3 tests/contracts/solution_discovery/check_draft.py contracts/proposals/examples/solution-discovery/service-only-v1.json
```

The checker validates structure and references, derives the blueprint from confirmed answers and
compares it with the supplied one.
