# Synthetic shared capacity explanation

[Issue #331](https://github.com/erp4us-org/erp4us/issues/331) provides an
executable, read-only fixture for a planner asking “Can build Y run in this
slot, what blocks it, and does this alternative fit?” The proof follows the
[shared-capacity proposal #127](https://github.com/erp4us-org/erp4us/issues/127)
and the website capacity concept. Run
`python3 -m unittest discover -s tests/contracts/capacity -v` directly, or
`./scripts/quality/check.sh --contracts` as in CI.

## Result from synthetic facts

| UTC window | Required resources | Explanation |
|---|---|---|
| 11:00–13:00, requested by build Y | Bench A and technician T1 | Both exclusive-capacity requirements are blocked by build X's committed 10:00–12:00 assignment. The findings identify the competing job, interval and source revisions. |
| 11:00–13:00, bench swap | Bench B and technician T1 | Bench B has downtime until 13:00; T1 still overlaps build X. |
| 13:00–15:00, candidate for build Y | Bench B and technician T1 | Both calendars and committed loads are verified for the entire slot. T1's acceptance-test qualification is valid up to 15:00. The fixture suggests this slot. |

A service lead can ask the same question about a qualified consultant. The
service-only fixture explains a 10:00–12:00 project conflict and suggests
12:00–14:00 using only the person's calendar, load and consulting
qualification. It needs no bench, BOM, inventory or warehouse (SC-06).

## Rules exercised

- V1 uses typed, immutable synthetic demands and resource snapshots. Each
  snapshot has tenant and organization, resource, source revision,
  observation time and explicit coverage. The fixture consumes a pinned
  complete snapshot per resource and fact kind (and per skill for
  qualifications). It takes a fixed `as_of` and accepts observations at most
  one hour old, inclusive. The hour is fixture policy; the asserted snapshot
  completeness and freshness are inputs for this proof.
- Use nonempty half-open UTC intervals `[start, end)`. Touching slots do not
  overlap. Adjacent working windows can cover a slot; even a one-minute gap,
  downtime or overlap with committed work prevents verification. The bench
  candidates are test benches by construction. The technician must hold the
  operation's required qualification for the whole interval; validity ending
  exactly at the slot's end is sufficient.
- Missing, stale, future or incomplete evidence is unknown. An explicit,
  covered empty load means no committed assignments. Exact snapshot and
  assignment replays are idempotent. Distinct snapshots for the same fact
  are ambiguous even if revision numbers differ; callers pin one version
  instead of the proof picking a winner. Within a load, conflicting intervals
  for one job or overlapping commitments on an exclusive resource also
  leave that load unknown. A verified blocker on another requirement still
  explains why the proposed slot cannot run.
- The caller supplies one candidate of the same duration and resource roles;
  the proof suggests it only if every requirement is verified simultaneously.
  The original demand is prospective; committed load is supplied separately.
  The proof makes no reservation or promise about a later schedule.
- A separately supplied fixture scope stands in for trusted authorization.
  Missing authorization, a foreign demand or any foreign snapshot returns
  the same denial before an explanation is produced. Assignment details
  appear only from the scoped fixture load. This tests the local denial rule;
  it does not establish live authorization or grant access.

## Owner evidence still needed

| Fact | Existing coverage and gap |
|---|---|
| Operation or service demand | [Manufacturing v1](../../contracts/openapi/manufacturing-v1.yaml) has revisioned product/run evidence, material preview, release and measured completion. [Inventory execution readiness](../../contracts/openapi/inventory-v1.yaml) reports held and missing inputs, not time or staff. Neither supplies a dated, simultaneous resource demand. Project/service work needs its own revisioned requirement for duration and skill ([PRJ-001](../requirements/catalog/PRJ.yaml), [SVC-001](../requirements/catalog/SVC.yaml)). |
| Calendar and downtime | No checked-in owner contract supplies scoped working windows, time off, maintenance holds or complete coverage. Agree how resource identity, operating calendars, site time zones, shifts and exceptions are reconciled ([AST-001](../requirements/catalog/AST.yaml), [MNT-001](../requirements/catalog/MNT.yaml)). |
| Qualification | No checked-in workforce contract supplies role-appropriate, date-effective eligibility for the needed skill ([HR-001](../requirements/catalog/HR.yaml)). Decide how expiry and revocation are reflected and what evidence can be disclosed without personnel documents. |
| Committed load | No checked-in scheduler supplies full, revisioned committed load across orders and projects. Establish the authority for exclusive capacity, completeness, corrections and cancellations. Decide who can see competing work and which shared resources, if any, can cross organizations; hidden load must never be treated as free. |

This is candidate evidence for #127 under #322. A future workspace or channel
would need authorized queries against the fact owners (#189/#191/#192). This
fixture changes no published contracts or alpha pins and adds no endpoint,
deployment, booking, migration or optimizer.
