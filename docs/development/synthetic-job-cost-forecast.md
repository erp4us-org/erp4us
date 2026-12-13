# Synthetic job completion forecast

[Issue #329](https://github.com/erp4us-org/erp4us/issues/329) is a read-only
fixture for a controller asking, “What will this job cost at completion, and
why did the estimate change?” Run it with
`python3 -m unittest discover -s tests/contracts/cost_forecast -v` or the
existing `./scripts/quality/check.sh --contracts` CI group.

The separate [authorized owner evidence proof](job-cost-owner-evidence.md)
reads one issued purchase line and keeps the full forecast unresolved.

## What the proof shows

| Synthetic build evidence (EUR) | Initial | After recognizing committed work | Alternate remaining estimate |
|---|---:|---:|---:|
| Approved baseline | 100,000 | 100,000 | 100,000 |
| Comparable plan to date | 45,000 | 55,000 | 55,000 |
| Recognized actuals | 50,000 | 60,000 | 60,000 |
| Open committed | 35,000 | 25,000 | 25,000 |
| Other estimate | 25,000 | 25,000 | 17,000 |
| Total remaining | 60,000 | 50,000 | 42,000 |
| Estimate at completion (EAC) | 110,000 | 110,000 | 102,000 |
| Completion variance vs. baseline (unfavorable) | 10,000 | 10,000 | 2,000 |
| Actual variance vs. comparable plan (unfavorable) | 5,000 | 5,000 | 5,000 |

EAC is actuals plus remaining. For this fixture, each commitment is already
valued at its gross cost and kept in the evidence even after recognition.
Recognized actuals explicitly linked to its line reduce the open balance.
The other estimate covers disjoint uncommitted work by construction. The
alternate changes only that estimate at the same business cutoff. The separate
consultancy example has effort and no inventory; its explicit empty commitment
snapshot proves zero open commitments, and its EAC is EUR 10,250.03.

## Evidence and limits

- Each frozen v1 snapshot covers one tenant, organization and job, declares its
  currency, and carries a synthetic source record and a sequential revision.
  The approved baseline has exactly one immutable revision in this proof.
  Later snapshots append revisions and retain earlier actual values. A
  correction replaces the selected view while the superseded revision remains
  available for explanation and replay.
- The inclusive `as_of` instant is the business cutoff; `known_at` limits which
  revisions were available. Each mutable input must explicitly cover the same
  `as_of` instant. A late correction at the same business cutoff is visible only
  once recorded. The proof uses UTC instants and forward-moving coverage
  per source, with no arbitrary backdating into an older covered period.
- Missing, stale, gapped, conflicting, duplicated or wrong-scope evidence
  prevents a total. A linked recognition with no corresponding commitment, or
  one that would overspend it, also prevents a total. Complete empty collections
  and explicit zero amounts are permitted. These in-memory snapshots assert
  completeness; a live reader would have to establish coverage and freshness
  independently.
- Amounts are prevalued, nonnegative integer cents, following the exact
  minor-unit arithmetic used by Sales and Procurement. Variances are signed:
  positive is unfavorable, negative favorable. No conversion or rounding is
  performed, and currency mixing is rejected.

## Decisions before a live endpoint

- **Ownership and facts:** Choose the owner of the scoped job or project,
  baseline approval, progress comparison and remaining-work estimate.
  Manufacturing can supply versioned plan and execution evidence for builds;
  Inventory owns stock movements, and Procurement owns purchase facts.
  Neither a stock movement nor a receipt projection proves recognized cost
  or a job-attributed financial commitment. Confirm which approved facts
  represent cost recognition, how commitments and actuals match without
  overlap, how cancellations and corrections are handled, and what is needed
  from project/service effort, external expenses and internal rate owners.
- **Comparable valuation:** Agree on eligible recognition dates, progress
  basis, cost categories and attribution; pin effective prices, rates, units,
  currency/FX, precision and rounding. Establish how to distinguish open,
  uncommitted, stale and unknown amounts and prove the cutoff across owners.
  Internal activity costs must not disclose personal pay.
- **Authorization:** Agree on a published, scoped interface with each owner
  and decide who can read totals, rates and source details. Verify tenant,
  organization, job and operation permissions from trusted identity for people,
  services and agents; enforce the same checks on drill-down and historical
  reads. The fixture's scope comparison is only a data consistency check.

This is candidate fixture evidence for
[#129](https://github.com/erp4us-org/erp4us/issues/129) under
[#322](https://github.com/erp4us-org/erp4us/issues/322). It has no provider,
transport, deployment, data migration, or posting behavior.
